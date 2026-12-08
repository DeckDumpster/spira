//! Refused bead events, grouped by (actor, event, from_state, refusal); one filing per class
//! over its baseline, repeated at most once per repeat window.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use serde_json::Value;
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    pub actor: String,
    pub event: String,
    pub from_state: String,
    pub refusal: String,
    pub n: u64,
    pub first_at: i64,
    pub last_at: i64,
    pub examples: Vec<(String, i64)>,
}

impl Class {
    pub fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.actor, self.event, self.from_state, self.refusal
        )
    }

    pub fn title(&self) -> String {
        format!(
            "refused {} from {} ({}) by {}",
            self.event, self.from_state, self.refusal, self.actor
        )
    }
}

pub struct Config {
    pub window_secs: u64,
    pub baseline: u64,
    pub repeat_secs: u64,
}

fn num(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn text(row: &Value, k: &str) -> String {
    row.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn examples(raw: &str) -> Vec<(String, i64)> {
    raw.split(',')
        .filter_map(|e| e.rsplit_once('@'))
        .filter_map(|(b, at)| Some((b.to_string(), at.parse().ok()?)))
        .collect()
}

/// `spira-lc ops-refusals` output: the clock it was measured against and the classes.
pub fn parse(json: &str) -> Result<(i64, Vec<Class>), String> {
    let doc: Value = serde_json::from_str(json.trim()).map_err(|e| format!("not JSON: {e}"))?;
    let now = doc
        .get("now")
        .and_then(num)
        .ok_or("no clock in the answer")?;
    let rows = doc
        .get("classes")
        .and_then(Value::as_array)
        .ok_or("no classes in the answer")?;
    let mut out = Vec::new();
    for r in rows {
        let n = r.get("n").and_then(num).ok_or("a class has no count")?;
        out.push(Class {
            actor: text(r, "actor"),
            event: text(r, "event"),
            from_state: text(r, "from_state"),
            refusal: text(r, "refusal"),
            n: u64::try_from(n).map_err(|_| "a class has a negative count")?,
            first_at: r.get("first_at").and_then(num).unwrap_or(0),
            last_at: r.get("last_at").and_then(num).unwrap_or(0),
            examples: examples(&text(r, "examples")),
        });
    }
    Ok((now, out))
}

/// Classes over baseline that were not filed within the repeat window, worst first.
pub fn due<'a>(
    classes: &'a [Class],
    cfg: &Config,
    state: &BTreeMap<String, i64>,
    now: i64,
) -> Vec<&'a Class> {
    let mut d: Vec<&Class> = classes
        .iter()
        .filter(|c| c.n > cfg.baseline)
        .filter(|c| {
            state
                .get(&c.key())
                .is_none_or(|t| now - t >= cfg.repeat_secs as i64)
        })
        .collect();
    d.sort_by(|a, b| b.n.cmp(&a.n).then_with(|| a.key().cmp(&b.key())));
    d
}

fn iso(epoch: i64) -> String {
    let (days, rem) = (epoch.div_euclid(86400), epoch.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn body(c: &Class, cfg: &Config) -> String {
    let mut b = format!(
        "{} refused `{}` events from state {} with refusal `{}` in the last {}s (baseline {}).\n\nCaller: {}\nFirst: {}\nLast: {}\n\nExamples (newest first):\n",
        c.n, c.event, c.from_state, c.refusal, cfg.window_secs, cfg.baseline, c.actor, iso(c.first_at), iso(c.last_at)
    );
    for (bead, at) in &c.examples {
        b.push_str(&format!("- {bead} at {}\n", iso(*at)));
    }
    b.push_str("\nFind why the caller repeats a move the machine refuses and fix the caller or the machine; `spira-lc ops-bead <bead>` shows the whole timeline.\n");
    b
}

/// The refused events of the last `window` seconds, from the store over `client`.
pub fn read_refusals(
    client: &spira_store::lc_call::LcClient,
    window: u64,
) -> Result<String, String> {
    let r = client
        .call(&["ops-refusals".to_string(), window.to_string()])
        .map_err(String::from)?;
    if r.code != 0 {
        return Err(format!(
            "spira-lc ops-refusals exited {}: {}",
            r.code, r.out
        ));
    }
    Ok(r.out)
}

/// One filing: an incident with `title` and `body`, in-process, exactly as
/// `incident file <title> -` files it.
pub fn file(title: &str, body: &str) -> Result<(), String> {
    incident::intake::file_payload_with(title, body.as_bytes(), declare)
}

/// A refusal class over its baseline is a count in a window, with no reading kept to end it.
pub fn declare(e: &mut incident::intake::Env) {
    e.clear = incident::clear::no_clear();
}
