//! The ledger a source-check session records: one row a line, each field after the first
//! separated by ` | `. A row it cannot read refuses the whole ledger, so no count rests on a
//! guess about what a line meant.

use ::bead::source_check::{row_fails, LEDGER_FORMS, OBSERVATION_RULE};
use serde_json::{json, Value};

/// A recorded ledger (the shape of [`Ledger::json`]), every row whole and on its own line; a row
/// a gaps count includes opens with `FAIL`.
pub fn printed(ledger: &Value) -> Vec<String> {
    let each = |key: &str| ledger[key].as_array().into_iter().flatten();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let quoted = |v: &Value| format!("\"{}\"", text(v));
    let line = |key: &str, row: &Value, fields: Vec<String>| {
        let mark = if row_fails(key, row) {
            "FAIL "
        } else {
            "     "
        };
        format!("{mark}{}", fields.join(" | "))
    };
    let mut out = Vec::new();
    for r in each("requirements") {
        let mut fields = vec!["requirement".into(), text(&r["mark"]), quoted(&r["quote"])];
        if r["draft_line"].is_string() {
            fields.push(format!("draft line: {}", quoted(&r["draft_line"])));
        }
        out.push(line("requirements", r, fields));
    }
    for a in each("adds") {
        out.push(line("adds", a, vec!["adds".into(), text(a)]));
    }
    for i in each("identity") {
        let held = |k: &str| format!("{k}: {}", text(&i[k]));
        out.push(line(
            "identity",
            i,
            vec![
                "identity".into(),
                text(&i["thing"]),
                held("name"),
                held("place"),
                held("authority"),
            ],
        ));
    }
    for p in each("premises") {
        let mut fields = vec!["premise".into(), text(&p["mark"]), quoted(&p["claim"])];
        if p["path"].is_string() {
            fields.push(text(&p["path"]));
        }
        out.push(line("premises", p, fields));
    }
    for o in each("observations") {
        out.push(line(
            "observations",
            o,
            vec!["observation".into(), quoted(&o["quote"]), text(&o["why"])],
        ));
    }
    for a in each("acceptance") {
        let failed = row_fails("acceptance", a);
        let mark = if failed { "fails" } else { "passes" };
        out.push(line(
            "acceptance",
            a,
            vec!["acceptance".into(), mark.into(), text(&a["step"])],
        ));
    }
    for d in each("defaults") {
        out.push(line(
            "defaults",
            d,
            vec!["default".into(), quoted(&d["question"]), text(&d["taken"])],
        ));
    }
    for a in each("artifacts") {
        let mut fields = vec!["artifact".into(), text(&a["mark"]), text(&a["url"])];
        if a["draft_line"].is_string() {
            fields.push(format!("draft line: {}", quoted(&a["draft_line"])));
        }
        out.push(line("artifacts", a, fields));
    }
    for s in each("starts") {
        out.push(line("starts", s, vec!["start".into(), quoted(s)]));
    }
    for u in each("uncarried") {
        out.push(line("uncarried", u, vec!["uncarried".into(), quoted(u)]));
    }
    for w in each("withholds") {
        out.push(line("withholds", w, vec!["withholds".into(), quoted(w)]));
    }
    for f in each("findings") {
        out.push(line("findings", f, vec!["finding".into(), text(f)]));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Delivered,
    Missing,
    Weakened,
    Contradicted,
    Deferred,
}

impl Mark {
    fn parse(s: &str) -> Option<Mark> {
        Some(match s {
            "delivered" => Mark::Delivered,
            "missing" => Mark::Missing,
            "weakened" => Mark::Weakened,
            "contradicted" => Mark::Contradicted,
            "deferred" => Mark::Deferred,
            _ => return None,
        })
    }

    fn word(self) -> &'static str {
        match self {
            Mark::Delivered => "delivered",
            Mark::Missing => "missing",
            Mark::Weakened => "weakened",
            Mark::Contradicted => "contradicted",
            Mark::Deferred => "deferred",
        }
    }

    fn fails(self) -> bool {
        matches!(self, Mark::Missing | Mark::Weakened | Mark::Contradicted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Premise {
    True,
    False,
    CouldNotCheck,
}

#[derive(Debug, Default, PartialEq)]
pub struct Ledger {
    requirements: Vec<(String, Mark, Option<String>)>,
    adds: Vec<String>,
    identity: Vec<(String, [String; 3])>,
    premises: Vec<(String, Premise, Option<String>)>,
    observations: Vec<(String, String)>,
    acceptance: Vec<(String, bool)>,
    defaults: Vec<(String, String)>,
    /// Each artifact and, where a draft names it, the line that does.
    artifacts: Vec<(String, Option<String>)>,
    starts: Vec<String>,
    findings: Vec<String>,
    /// The plan's specifications no draft carries.
    uncarried: Vec<String>,
    /// The draft lines that withhold the plan from a builder.
    withholds: Vec<String>,
}

fn unquoted(s: &str) -> String {
    let s = s.trim();
    s.strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(s)
        .to_string()
}

fn squeezed(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Ledger {
    /// The ledger `text` holds. A quoted draft line must be one of the judged `bodies`, and a premise
    /// marked true must name a path `path_exists` finds.
    pub fn parse(
        text: &str,
        bodies: &[&str],
        path_exists: &dyn Fn(&str) -> bool,
    ) -> Result<Ledger, String> {
        let mut ledger = Ledger::default();
        let held: Vec<String> = bodies.iter().map(|b| squeezed(b)).collect();
        let drafted = |line: &str| held.iter().any(|b| b.contains(&squeezed(line)));
        let forms = LEDGER_FORMS.join("; ");
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (kind, rest) = line.split_once(':').ok_or_else(|| {
                format!("cannot read the ledger row {line:?}; the forms are {forms}")
            })?;
            let fields: Vec<&str> = rest.split(" | ").map(str::trim).collect();
            let bad = |why: &str| format!("the ledger row {line:?}: {why}; the forms are {forms}");
            match kind.trim() {
                "requirement" => {
                    let [quote, mark, tail @ ..] = fields.as_slice() else {
                        return Err(bad("a requirement names its quote and its mark"));
                    };
                    let mark = Mark::parse(mark).ok_or_else(|| bad("an unknown mark"))?;
                    let said = tail.first().map(|l| unquoted(l)).filter(|l| !l.is_empty());
                    if mark == Mark::Delivered && said.is_none() {
                        return Err(bad(
                            "a delivered requirement quotes the draft line that delivers it",
                        ));
                    }
                    if said.as_deref().is_some_and(|l| !drafted(l)) {
                        return Err(bad("the draft line quoted is in none of the drafts judged"));
                    }
                    if unquoted(quote).is_empty() {
                        return Err(bad("an empty quote of the source"));
                    }
                    ledger.requirements.push((unquoted(quote), mark, said));
                }
                "adds" => ledger.adds.push(rest.trim().to_string()),
                "identity" => {
                    let [thing, rest @ ..] = fields.as_slice() else {
                        return Err(bad("an identity names the thing drafted"));
                    };
                    let mut held = [String::new(), String::new(), String::new()];
                    for (at, key) in ["name", "place", "authority"].into_iter().enumerate() {
                        let value = rest
                            .iter()
                            .find_map(|f| f.strip_prefix(key)?.strip_prefix(':'))
                            .map(str::trim)
                            .filter(|v| matches!(*v, "holds" | "differs"))
                            .ok_or_else(|| bad(&format!("{key} is `holds` or `differs`")))?;
                        held[at] = value.to_string();
                    }
                    ledger.identity.push(((*thing).to_string(), held));
                }
                "premise" => {
                    let [claim, mark, tail @ ..] = fields.as_slice() else {
                        return Err(bad("a premise names its claim and its mark"));
                    };
                    let path = tail
                        .first()
                        .map(|p| p.trim_matches('`').to_string())
                        .filter(|p| !p.is_empty());
                    let mark = match *mark {
                        "true" => Premise::True,
                        "false" => Premise::False,
                        "could-not-check" => Premise::CouldNotCheck,
                        _ => return Err(bad("a premise is true, false or could-not-check")),
                    };
                    if mark == Premise::True {
                        let Some(path) = &path else {
                            return Err(bad(
                                "a premise marked true names its path at the landing ref",
                            ));
                        };
                        if !path_exists(path) {
                            return Err(bad(&format!("the landing ref holds no path `{path}`")));
                        }
                    }
                    ledger.premises.push((unquoted(claim), mark, path));
                }
                "observation" => {
                    let [quote, why] = fields.as_slice() else {
                        return Err(bad("an observation names its draft line and why"));
                    };
                    let quote = unquoted(quote);
                    if quote.is_empty() {
                        return Err(bad("an observation quotes a draft line"));
                    }
                    if !drafted(&quote) {
                        return Err(bad(&format!(
                            "the draft line quoted is in none of the drafts judged. {OBSERVATION_RULE}"
                        )));
                    }
                    ledger.observations.push((quote, (*why).to_string()));
                }
                "acceptance" => {
                    let [step, mark] = fields.as_slice() else {
                        return Err(bad("an acceptance step names itself and passes or fails"));
                    };
                    let passes = match *mark {
                        "passes" => true,
                        "fails" => false,
                        _ => return Err(bad("an acceptance step passes or fails")),
                    };
                    ledger.acceptance.push(((*step).to_string(), passes));
                }
                "default" => {
                    let [question, taken] = fields.as_slice() else {
                        return Err(bad("a default names its question and the default taken"));
                    };
                    let (question, taken) = (unquoted(question), unquoted(taken));
                    if question.is_empty() || taken.is_empty() {
                        return Err(bad("an empty question or default"));
                    }
                    ledger.defaults.push((question, taken));
                }
                "artifact" => {
                    let (url, said) = match fields.as_slice() {
                        [url, "unnamed"] => (*url, None),
                        [url, "named", said] => (*url, Some(unquoted(said))),
                        _ => return Err(bad(
                            "an artifact is named, with the draft line that names it, or unnamed",
                        )),
                    };
                    let url = url.trim_matches(['<', '>', '`']).to_string();
                    if let Some(said) = &said {
                        if !drafted(said) {
                            return Err(bad(
                                "the draft line quoted is in none of the drafts judged",
                            ));
                        }
                        if !said.contains(&url) {
                            return Err(bad(
                                "the draft line quoted does not name the artifact's URL",
                            ));
                        }
                    }
                    ledger.artifacts.push((url, said));
                }
                "start" => {
                    let said = unquoted(rest);
                    if said.is_empty() || !drafted(&said) {
                        return Err(bad("the draft line quoted is in none of the drafts judged"));
                    }
                    ledger.starts.push(said);
                }
                "finding" => ledger.findings.push(rest.trim().to_string()),
                "uncarried" => {
                    let said = unquoted(rest);
                    if said.is_empty() {
                        return Err(bad("an empty quote of the plan"));
                    }
                    ledger.uncarried.push(said);
                }
                "withholds" => {
                    let said = unquoted(rest);
                    if said.is_empty() || !drafted(&said) {
                        return Err(bad("the draft line quoted is in none of the drafts judged"));
                    }
                    ledger.withholds.push(said);
                }
                other => return Err(bad(&format!("an unknown row kind {other:?}"))),
            }
        }
        Ok(ledger)
    }

    /// The `artifacts` no row is about.
    pub fn unwalked<'a>(&self, artifacts: &'a [String]) -> Vec<&'a str> {
        artifacts
            .iter()
            .filter(|a| !self.artifacts.iter().any(|(url, _)| url == *a))
            .map(String::as_str)
            .collect()
    }

    /// The rows that make a verdict gaps: a requirement missing, weakened or contradicted, a
    /// premise that is false, an acceptance step that fails, an artifact unnamed, another starting
    /// point, a finding, a specification of the plan no draft carries and a line withholding it.
    pub fn failures(&self) -> usize {
        self.requirements
            .iter()
            .filter(|(_, m, _)| m.fails())
            .count()
            + self
                .premises
                .iter()
                .filter(|(_, p, _)| *p == Premise::False)
                .count()
            + self.acceptance.iter().filter(|(_, ok)| !ok).count()
            + self
                .artifacts
                .iter()
                .filter(|(_, said)| said.is_none())
                .count()
            + self.starts.len()
            + self.findings.len()
            + self.uncarried.len()
            + self.withholds.len()
    }

    pub fn walks_the_source(&self) -> bool {
        !self.requirements.is_empty()
    }

    pub fn finds(&self, words: &str) -> bool {
        self.findings.iter().any(|f| f.contains(words))
    }

    pub fn json(&self) -> Value {
        json!({
            "requirements": self.requirements.iter().map(|(q, m, l)| json!({"quote": q, "mark": m.word(), "draft_line": l})).collect::<Vec<_>>(),
            "adds": self.adds,
            "identity": self.identity.iter().map(|(t, [n, p, a])| json!({"thing": t, "name": n, "place": p, "authority": a})).collect::<Vec<_>>(),
            "premises": self.premises.iter().map(|(c, p, path)| json!({"claim": c, "mark": match p { Premise::True => "true", Premise::False => "false", Premise::CouldNotCheck => "could-not-check" }, "path": path})).collect::<Vec<_>>(),
            "observations": self.observations.iter().map(|(q, w)| json!({"quote": q, "why": w})).collect::<Vec<_>>(),
            "acceptance": self.acceptance.iter().map(|(s, ok)| json!({"step": s, "passes": ok})).collect::<Vec<_>>(),
            "defaults": self.defaults.iter().map(|(q, t)| json!({"question": q, "taken": t})).collect::<Vec<_>>(),
            "artifacts": self.artifacts.iter().map(|(u, l)| json!({"url": u, "mark": if l.is_some() { "named" } else { "unnamed" }, "draft_line": l})).collect::<Vec<_>>(),
            "starts": self.starts,
            "findings": self.findings,
            "uncarried": self.uncarried,
            "withholds": self.withholds,
        })
    }
}
