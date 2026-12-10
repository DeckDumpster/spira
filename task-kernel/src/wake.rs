//! The wake a row declares: what it reads, the files and units it watches, its topics and its period.

use std::path::PathBuf;

use crate::topics::topics_for;
#[cfg(test)]
use crate::topics::topics_in;
use crate::{Duty, Settings, Task};

/// The wake a row's other declarations make, unchanged.
pub fn keep<S>(_: &S, wake: runtime::Wake) -> runtime::Wake {
    wake
}

/// Row `t`'s wake under `s`, with the files whose arrival is a cause of its own and the ones whose change is not.
pub fn of<S: Settings, E>(
    t: &Task<S, E>,
    s: &S,
    arrivals: Vec<PathBuf>,
    ignored: Vec<PathBuf>,
) -> runtime::Wake {
    let topics = topics_for(t, s);
    wake_with(t, s, arrivals, ignored, topics)
}

/// [`of`] with the topics of the registry `reg` spelled out for `ref/@land` and `ref/@publish`.
#[cfg(test)]
pub(crate) fn of_in<S: Settings, E>(
    t: &Task<S, E>,
    s: &S,
    arrivals: Vec<PathBuf>,
    ignored: Vec<PathBuf>,
    reg: Option<&spira_config::repos::Registry>,
) -> runtime::Wake {
    wake_with(t, s, arrivals, ignored, topics_in(t, s, reg))
}

fn wake_with<S: Settings, E>(
    t: &Task<S, E>,
    s: &S,
    arrivals: Vec<PathBuf>,
    ignored: Vec<PathBuf>,
    topics: Vec<String>,
) -> runtime::Wake {
    let base = runtime::Wake {
        reads: t.reads.prefixes().to_vec(),
        files: (t.files)(s),
        arrivals,
        ignored,
        units: (t.units)(s),
        forge: t.forge.to_vec(),
        topics,
        min_gap_ms: (t.cadence_ms)(s),
        period_ms: t
            .period
            .filter(|p| p.duty != Duty::Backstop)
            .map(|p| (p.every)(s)),
        backstop_ms: t
            .period
            .filter(|p| p.duty == Duty::Backstop)
            .map(|p| (p.every)(s)),
        ..Default::default()
    };
    (t.wake)(s, base)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::fixture::Pins;
    use crate::row_fixture::row;

    #[test_id(tyzrsn3)]
    #[test]
    fn a_wake_carries_the_rows_causes_with_a_backstop_kept_apart_from_a_period() {
        let s = Pins::of(&[]);
        let mut t = row(runtime::Plane::Work, &[]);
        t.period = Some(crate::Period::new(Duty::Poll, "why", |_| 7));
        let w = of(&t, &s, vec![PathBuf::from("a")], vec![PathBuf::from("i")]);
        assert_eq!(
            (w.period_ms, w.backstop_ms, w.min_gap_ms),
            (Some(7), None, 5)
        );
        assert_eq!(w.reads, ["lifecycle/"]);
        assert_eq!(w.files, [PathBuf::from("run/f")]);
        assert_eq!(w.units, ["u"]);
        assert_eq!(
            (w.arrivals, w.ignored),
            (vec![PathBuf::from("a")], vec![PathBuf::from("i")])
        );
        t.period = Some(crate::Period::new(Duty::Backstop, "why", |_| 9));
        let w = of(&t, &s, vec![], vec![]);
        assert_eq!((w.period_ms, w.backstop_ms), (None, Some(9)));
    }

    #[test_id(t0oakin)]
    #[test]
    fn a_row_with_no_period_wakes_on_no_elapsed_time() {
        let w = of(
            &row(runtime::Plane::Work, &[]),
            &Pins::of(&[]),
            vec![],
            vec![],
        );
        assert_eq!((w.period_ms, w.backstop_ms), (None, None));
    }

    #[test_id(tfmoh5o)]
    #[test]
    fn a_wake_hears_a_units_end_beside_the_topics_the_row_declares() {
        let mut t = row(runtime::Plane::Work, &[]);
        t.topics = &["x/y"];
        let w = of(&t, &Pins::of(&[]), vec![], vec![]);
        assert_eq!(w.topics.len(), 2);
        assert_eq!(w.topics[0], "x/y");
        assert!(w.topics[1].contains('u'), "{:?}", w.topics);
    }

    #[test_id(ttpv3c0)]
    #[test]
    fn a_row_adds_to_its_wake_what_its_other_declarations_cannot_state() {
        let s = Pins::of(&[]);
        let mut t = row(runtime::Plane::Work, &[]);
        assert!(!of(&t, &s, vec![], vec![]).keys);
        t.wake = |_, w| runtime::Wake {
            keys: true,
            arrivals: w.files.clone(),
            ..w
        };
        let w = of(&t, &s, vec![], vec![]);
        assert_eq!((w.keys, w.arrivals), (true, vec![PathBuf::from("run/f")]));
    }
}
