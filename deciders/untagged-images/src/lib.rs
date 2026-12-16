//! UNTAGGED IMAGES: the positive control on testenv's own image cleanup. The declared container backend's store holding
//! more dangling images than the configured bound is a gap, because the disk under it fills
//! silently otherwise. No step is declared: a gap standing past the grace is handed to an incident.
//! No storage root (the backend absent) is no check.

use decider::{Ask, Decider, Decision, Input, Row, Values};

use crate::host_wire::{self as wire, Carry, HostRow, ImagesSeen, Judged};
use crate::row_hysteresis::{self as hysteresis, Limits, Reading};

pub const NAME: &str = "untagged-images";
const MAX_KEY: &str = "SPIRA_UNTAGGED_IMAGES_MAX";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "untagged-images",
        verb: "none declared",
    },
    read: wire::IMAGES_READ,
    steps: false,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub limits: Limits,
    pub max: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

fn judge(body: &str, max: u64) -> Result<Judged, String> {
    let seen: ImagesSeen = serde_json::from_str(body)
        .map_err(|e| format!("{}: unreadable: {e}", wire::IMAGES_READ))?;
    let reading = match (&seen.held, &seen.root, seen.dangling) {
        (Some(_), _, _) => Reading::Unknown,
        _ if seen.slow.is_some() => Reading::Slow {
            who: "the container backend".into(),
            why: seen.slow.clone().unwrap_or_default(),
        },
        (None, None, _) => Reading::Gap(0.0),
        (None, Some(_), None) => Reading::Unreadable(format!(
            "{} could not list its dangling images",
            seen.backend.as_deref().unwrap_or("the container backend")
        )),
        (None, Some(_), Some(n)) => Reading::Gap(if n > max { 1.0 } else { 0.0 }),
    };
    Ok(Judged {
        reading,
        steps: vec![],
    })
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn period_ms(config: &Config) -> u64 {
        config.limits.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Config, String> {
        let raw = values.get(MAX_KEY)?;
        Ok(Config {
            limits: Limits::configure(values)?,
            max: raw
                .trim()
                .parse()
                .map_err(|_| format!("{MAX_KEY} is not a valid value: {raw:?}"))?,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let cfg = input.config;
        wire::turn(&ROW, input, &cfg.limits, &(), |body| judge(body, cfg.max))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_wire::fixture::*;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS};

    fn config() -> Config {
        Decide::configure(&values(&[(MAX_KEY, "7")])).unwrap()
    }

    fn seen(root: Option<&str>, dangling: Option<u64>) -> ImagesSeen {
        ImagesSeen {
            held: None,
            root: root.map(String::from),
            dangling,
            backend: Some("docker".into()),
            slow: None,
        }
    }

    fn turns_until(until: u64, seen: &ImagesSeen) -> Vec<Decision<Carry>> {
        standing(
            &Decide,
            &config(),
            BACKSTOP_MS,
            until,
            &answered(wire::IMAGES_READ, seen),
        )
    }

    fn raised(turns: &[Decision<Carry>]) -> Vec<(String, String)> {
        turns.iter().flat_map(|d| incidents(&d.effects)).collect()
    }

    #[test_id(tklsaky)]
    #[test]
    fn a_wake_asks_the_source_for_the_dangling_images() {
        let d = turn_of(
            &Decide,
            &config(),
            0,
            &Carry::default(),
            &decider::Event::Woke,
        );
        let [decider::Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, "source-host.images.read");
    }

    #[test_id(tgxyzcp)]
    #[test]
    fn more_dangling_images_than_the_bound_are_handed_to_an_incident_once_past_the_grace() {
        let over = seen(Some("graph"), Some(8));
        assert!(raised(&turns_until(GRACE_MS - BACKSTOP_MS, &over)).is_empty());
        let late = turns_until(GRACE_MS + 2 * BACKSTOP_MS, &over);
        assert_eq!(
            raised(&late),
            [(
                "reconciler:untagged-images".to_string(),
                "reconciler row untagged-images: a gap with no declared step has stood past grace"
                    .to_string()
            )]
        );
        assert!(late.iter().all(|d| steps(&d.effects).is_empty()));
    }

    #[test_id(tjfrdqa)]
    #[test]
    fn images_at_the_bound_or_no_backend_store_are_no_gap() {
        assert!(raised(&turns_until(GRACE_MS * 2, &seen(Some("graph"), Some(7)))).is_empty());
        assert!(raised(&turns_until(GRACE_MS * 2, &seen(None, None))).is_empty());
    }

    #[test_id(tcl9ktg)]
    #[test]
    fn a_store_the_backend_could_not_list_is_unreadable_naming_the_backend() {
        let body = serde_json::to_string(&seen(Some("graph"), None)).unwrap();
        let Reading::Unreadable(why) = judge(&body, 7).unwrap().reading else {
            panic!("a root with no count must be unreadable")
        };
        assert!(why.starts_with("docker could not list"), "{why}");
    }

    #[test_id(tsxpssk)]
    #[test]
    fn nothing_is_handed_on_while_the_world_is_halted_or_the_remedies_lane_is_stopped() {
        let mut held = seen(Some("graph"), Some(99));
        held.held = Some("reconciler: remedies lane stopped".into());
        assert!(raised(&turns_until(GRACE_MS * 2, &held)).is_empty());
    }

    #[test_id(t615bj2)]
    #[test]
    fn a_source_reported_down_reaches_the_row_as_an_unread_reading_and_nothing_is_stepped() {
        let d = standing(
            &Decide,
            &config(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(wire::IMAGES_READ, "source-host exited"),
        );
        assert_eq!(raised(&d).len(), 1);
        assert!(raised(&d)[0].1.contains("unanswered past grace"));
        assert!(d.iter().all(|t| steps(&t.effects).is_empty()));
    }

    #[test_id(tz3rep7)]
    #[test]
    fn a_backend_slow_past_the_grace_is_raised_once_as_slow_with_its_time() {
        for root in [Some("graph"), None] {
            let slow = ImagesSeen {
                slow: Some("docker images was cut off after 5003 ms".into()),
                ..seen(root, None)
            };
            assert!(raised(&turns_until(GRACE_MS - BACKSTOP_MS, &slow)).is_empty());
            let late = turns_until(GRACE_MS + 2 * BACKSTOP_MS, &slow);
            assert_eq!(
                raised(&late),
                [(
                    "reconciler:untagged-images".to_string(),
                    "reconciler row untagged-images: the container backend is slow to answer past grace"
                        .to_string()
                )],
                "{root:?}"
            );
            let bodies: Vec<_> = late
                .iter()
                .flat_map(|d| crate::row_hysteresis::fixture::calls(&d.effects))
                .filter(|argv| argv[0] == "incidents")
                .map(|argv| argv[2].clone())
                .collect();
            assert!(bodies[0].contains("cut off after 5003 ms"), "{bodies:?}");
        }
    }

    #[test_id(trudhyc)]
    #[test]
    fn a_bound_that_is_not_a_number_is_refused_by_name() {
        let why = Decide::configure(&values(&[(MAX_KEY, "many")])).unwrap_err();
        assert!(why.contains(MAX_KEY), "{why}");
        assert_eq!(config().limits, limits());
    }
}
