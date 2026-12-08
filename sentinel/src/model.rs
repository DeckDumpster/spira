//! The data the sentinel reads (DESIGN.md §3), with serde. Every reader is lenient the way
//! the python it replaces was: unknown fields ignored, null or absent → default.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

fn nullable<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// A bead row from `bd list --json` / `bd show --json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Bead {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub status: String,
    #[serde(default)]
    pub issue_type: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub labels: Vec<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub dependencies: Vec<Dep>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Dep {
    #[serde(default)]
    pub depends_on_id: Option<String>,
    /// `bd show`'s shape names the target `id`.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, alias = "dependency_type")]
    pub r#type: Option<String>,
    /// Present only in `bd show`'s dependency objects.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
}

impl Dep {
    pub fn target(&self) -> Option<&str> {
        self.depends_on_id.as_deref().or(self.id.as_deref())
    }
}

impl Bead {
    pub fn has(&self, l: &str) -> bool {
        self.labels.iter().any(|x| x == l)
    }
    pub fn label_value(&self, prefix: &str) -> Option<&str> {
        self.labels.iter().find_map(|l| l.strip_prefix(prefix))
    }
    pub fn typ(&self) -> &str {
        self.issue_type.as_deref().unwrap_or("")
    }
}

/// `bd … --json` payloads can carry warnings before the JSON (lib.sh `json_only`): drop
/// every line before the first that starts with `[` or `{`.
pub fn json_only(s: &str) -> &str {
    let mut off = 0;
    for line in s.split_inclusive('\n') {
        if line.starts_with('[') || line.starts_with('{') {
            return &s[off..];
        }
        off += line.len();
    }
    ""
}

/// A list or a single object → rows. Err when it is not JSON at all.
pub fn parse_beads(s: &str) -> Result<Vec<Bead>, String> {
    let body = json_only(s);
    let v: Value = serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?;
    let items = match v {
        Value::Array(a) => a,
        Value::Null => Vec::new(),
        o => vec![o],
    };
    Ok(items
        .into_iter()
        .filter_map(|i| serde_json::from_value::<Bead>(i).ok())
        .collect())
}

/// One `spira-lc list` row. Dolt returns columns string-valued, so each field accepts a
/// string or its native JSON type; `holds` is a JSON array or a JSON-encoded string of one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LcRow {
    pub bead_id: String,
    pub state: String,
    pub holder: Option<String>,
    pub lease_until: Option<i64>,
    pub holds: Vec<String>,
    pub tip: Option<String>,
    pub stack: Vec<String>,
    pub version: Option<String>,
    pub reason: Option<String>,
    pub updated_at: Option<i64>,
    pub stack_tips: std::collections::BTreeMap<String, String>,
    pub known_red: bool,
    pub takeover_owner: Option<String>,
}

fn scalar(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

pub fn parse_holds(v: Option<&Value>) -> Vec<String> {
    let arr = match v {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::String(s)) if !s.trim().is_empty() => match serde_json::from_str::<Value>(s) {
            Ok(Value::Array(a)) => a,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    arr.into_iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

fn stack_object(v: Option<&Value>) -> serde_json::Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m.clone(),
        Some(Value::String(s)) if !s.trim().is_empty() => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(m)) => m,
            _ => Default::default(),
        },
        _ => Default::default(),
    }
}

/// The prerequisite ids of a row's `stack` (a JSON object, or a JSON-encoded string of one).
pub fn parse_stack(v: Option<&Value>) -> Vec<String> {
    stack_object(v).into_iter().map(|(k, _)| k).collect()
}

/// The `prereq -> tip` pairs of the same `stack`.
pub fn parse_stack_tips(v: Option<&Value>) -> std::collections::BTreeMap<String, String> {
    stack_object(v)
        .into_iter()
        .filter_map(|(k, t)| Some((k, t.as_str()?.to_string())))
        .collect()
}

pub fn parse_lc_rows(s: &str) -> Result<Vec<LcRow>, String> {
    let v: Value =
        serde_json::from_str(s.trim()).map_err(|e| format!("spira-lc list: not JSON: {e}"))?;
    let Value::Array(a) = v else {
        return Ok(Vec::new());
    };
    Ok(a.iter()
        .map(|r| LcRow {
            bead_id: scalar(r.get("bead_id")).unwrap_or_default(),
            state: scalar(r.get("state")).unwrap_or_default(),
            holder: scalar(r.get("holder")).filter(|h| !h.is_empty()),
            lease_until: scalar(r.get("lease_until"))
                .and_then(|x| x.trim().parse::<f64>().ok())
                .map(|f| f as i64),
            holds: parse_holds(r.get("holds")),
            tip: scalar(r.get("tip")).filter(|x| !x.is_empty()),
            stack: parse_stack(r.get("stack")),
            version: scalar(r.get("version")),
            reason: scalar(r.get("reason")).filter(|x| !x.is_empty()),
            updated_at: scalar(r.get("updated_at"))
                .and_then(|x| x.trim().parse::<f64>().ok())
                .map(|f| f as i64),
            stack_tips: parse_stack_tips(r.get("stack")),
            known_red: matches!(scalar(r.get("known_red")).as_deref(), Some("1" | "true")),
            takeover_owner: r
                .get("takeover")
                .and_then(|t| scalar(t.get("owner")))
                .filter(|o| !o.is_empty()),
        })
        .filter(|r| !r.bead_id.is_empty())
        .collect())
}

/// `KEY=<digits or ->` lines of a status file (the old `sed -n … | eval`).
pub fn status_fields(text: &str, prefix: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let ok_key =
                k.starts_with(prefix) && k[prefix.len()..].chars().all(|c| c.is_ascii_uppercase());
            let ok_val = v.chars().all(|c| c.is_ascii_digit() || c == '-');
            (ok_key && ok_val).then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(trs717u)]
    #[test]
    fn lc_rows_carry_the_takeover_owner_the_list_prints() {
        let s = r#"[{"bead_id":"a","state":"READY","takeover":{"by":"op","owner":"direct@1.2"}},{"bead_id":"b","state":"READY","takeover":null},{"bead_id":"c","state":"READY"}]"#;
        let r = parse_lc_rows(s).unwrap();
        assert_eq!(
            r.iter()
                .map(|r| r.takeover_owner.as_deref())
                .collect::<Vec<_>>(),
            [Some("direct@1.2"), None, None]
        );
    }

    #[test_id(tt5l24u)]
    #[test]
    fn beads_tolerate_nulls_warnings_and_single_objects() {
        let s = "warning: something\n[{\"id\":\"a\",\"labels\":null,\"status\":\"open\",\"dependencies\":null},{\"id\":\"b\",\"dependencies\":[{\"issue_id\":\"b\",\"depends_on_id\":\"a\",\"type\":\"blocks\"}]}]";
        let v = parse_beads(s).unwrap();
        assert_eq!(v.len(), 2);
        assert!(v[0].labels.is_empty());
        assert_eq!(v[1].dependencies[0].target(), Some("a"));
        assert_eq!(v[1].dependencies[0].r#type.as_deref(), Some("blocks"));
        let one = parse_beads(
            "{\"id\":\"x\",\"dependencies\":[{\"id\":\"y\",\"dependency_type\":\"supersedes\"}]}",
        )
        .unwrap();
        assert_eq!(one[0].dependencies[0].target(), Some("y"));
        assert_eq!(one[0].dependencies[0].r#type.as_deref(), Some("supersedes"));
        assert!(parse_beads("nope").is_err());
        assert!(parse_beads("").is_err());
    }

    #[test_id(tvlstwc)]
    #[test]
    fn lc_rows_accept_strings_and_encoded_holds() {
        let s = r#"[{"bead_id":"a","state":"WORKING","holder":"","lease_until":"1700","holds":"[\"wait\"]","version":"4"},
                    {"bead_id":"b","state":"READY","holder":"x","lease_until":null,"holds":["poison"],"version":7}]"#;
        let r = parse_lc_rows(s).unwrap();
        assert_eq!(r[0].holder, None);
        assert_eq!(r[0].lease_until, Some(1700));
        assert_eq!(r[0].holds, vec!["wait"]);
        assert_eq!(r[1].version.as_deref(), Some("7"));
        assert_eq!(r[1].holds, vec!["poison"]);
        assert!(parse_lc_rows("cannot tell").is_err());
    }

    #[test_id(t1bqdcf)]
    #[test]
    fn lc_rows_carry_the_stack_tips_and_the_known_red_column() {
        let s = r#"[{"bead_id":"b","state":"WORKING","stack":"{\"a\":\"t1\"}","known_red":"0"},
                    {"bead_id":"a","state":"CERTIFIED","stack":{},"known_red":1}]"#;
        let r = parse_lc_rows(s).unwrap();
        assert_eq!(r[0].stack_tips.get("a").map(String::as_str), Some("t1"));
        assert!(!r[0].known_red && r[1].known_red);
    }

    #[test_id(tu4ti2h)]
    #[test]
    fn status_fields_only_take_digit_values() {
        let f = status_fields(
            "SP_LAND_AT=100\nSP_LAND_RC=2\nSP_LAND_X=abc\nOTHER=1\nSP_LAND_moved=3\n",
            "SP_LAND_",
        );
        assert_eq!(
            f,
            vec![
                ("SP_LAND_AT".into(), "100".into()),
                ("SP_LAND_RC".into(), "2".into())
            ]
        );
    }
}
