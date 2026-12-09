//! A source that reads the config registry or delta, found by the door it opens them through.

use crate::cover::Shape;
use crate::rust::classify;

pub const MANIFEST_DIR: &str = concat!("CARGO_MANIFEST", "_DIR");
pub const REGISTRY_PATHS: [&str; 2] = [
    concat!("spira/", "conf.d"),
    concat!("spira/", "config-delta"),
];
const HOME_DOOR: &str = "locate_home_for_process";
const HOME_PATHS: [&str; 2] = ["\"conf.d", "\"config-delta"];
const DELTA_LOAD: &str = concat!("config_delta::", "load(");

/// The 1-based line of the file's first statement, in its comment-stripped text, that names a
/// door and the registry or delta, however many lines rustfmt gives it.
pub fn first_read(src: &[u8]) -> Option<usize> {
    let cl = classify(src);
    let code = String::from_utf8_lossy(&cl.without_comments()).into_owned();
    if !code.contains(MANIFEST_DIR) && !code.contains(HOME_DOOR) {
        return None;
    }
    let shape = Shape::new(&cl);
    let text = cl.without_comments();
    let mut at = 0;
    while at < text.len() {
        let (from, to) = shape.statement(at);
        let s = String::from_utf8_lossy(&text[from..to]);
        let needle = [(MANIFEST_DIR, &REGISTRY_PATHS), (HOME_DOOR, &HOME_PATHS)]
            .into_iter()
            .find(|(door, paths)| s.contains(door) && paths.iter().any(|p| s.contains(p)))
            .map(|(door, _)| door)
            .or_else(|| s.contains(DELTA_LOAD).then_some(DELTA_LOAD));
        if let Some(n) = needle {
            let offset = text[from..to]
                .windows(n.len())
                .position(|w| w == n.as_bytes())
                .unwrap_or(0);
            return Some(cl.line_of(from + offset));
        }
        at = to + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRAPPED: [&str; 2] = [
        "fn f() {\n    let registry = locate_home_for_process().expect(\"the harness home\").join(\"conf.d\").join(\"A_KEY\");\n}\n",
        "fn f() {\n    let registry = locate_home_for_process()\n        .expect(\"the harness home\")\n        .join(\"conf.d\")\n        .join(\"A_KEY\");\n}\n",
    ];

    #[test_id(ta9z35x)]
    #[test]
    fn a_registry_read_wrapped_over_lines_is_still_found_at_its_first_line() {
        assert_eq!(
            WRAPPED.map(|s| first_read(s.as_bytes())),
            [Some(2), Some(2)]
        );
        assert_eq!(first_read(b"fn f() { locate_home_for_process(); }"), None);
    }

    #[test_id(tz1m6xz)]
    #[test]
    fn a_delta_load_counts_only_beside_a_door() {
        let load = format!("fn f() {{ let _ = {DELTA_LOAD}p); }}\n");
        assert_eq!(first_read(load.as_bytes()), None);
        let beside = format!("fn f() {{ let _ = env!(\"{MANIFEST_DIR}\"); {DELTA_LOAD}p); }}\n");
        assert_eq!(first_read(beside.as_bytes()), Some(1));
    }
}
