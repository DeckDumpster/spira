//! Parses the fixed `[YYYY-MM-DDTHH:MM:SSZ]` stamp a watcher may prefix its own lines with
//! (`notify`'s "producer's own clock").

pub use watcher_pure::iso8601::parse_utc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(toligc0)]
    #[test]
    fn the_shared_formatter_round_trips_through_parse() {
        for s in [
            "1970-01-01T00:00:00Z",
            "2026-09-30T00:00:00Z",
            "2024-02-29T12:34:56Z",
        ] {
            let e = parse_utc(s).unwrap();
            assert_eq!(spira_world::clock::utc_iso(e), s);
        }
    }
}
