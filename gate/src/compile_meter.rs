//! What a unit trial's compile wrote: bytes to disk per phase, the build directory's growth, and
//! the test binaries the build phase linked. A reading that cannot be taken is `None`, never zero.

use crate::ports::World;
use std::path::Path;

/// One compile phase: what its cargo process tree wrote, and how much the build directory grew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub written: Option<u64>,
    pub dir_growth: Option<u64>,
}

fn add(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    Some(a? + b?)
}

impl Reading {
    pub fn plus(self, o: Reading) -> Reading {
        Reading {
            written: add(self.written, o.written),
            dir_growth: add(self.dir_growth, o.dir_growth),
        }
    }
}

/// The compile phases a trial ran; a phase that did not run is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compile {
    pub tools: Option<Reading>,
    pub build: Option<Reading>,
    pub test_binaries: u64,
    /// Those of them no build wrote; `None` once one build's could not be told.
    pub reused: Option<u64>,
}

fn merge(slot: &mut Option<Reading>, r: Reading) {
    *slot = Some(slot.map_or(r, |s| s.plus(r)));
}

impl Compile {
    pub fn add_tools(&mut self, r: Reading) {
        merge(&mut self.tools, r);
    }

    pub fn add_build(&mut self, r: Reading, build_output: &str, reused: Option<u64>) {
        let listed = executables(build_output).len() as u64;
        self.reused = match (self.build.is_some(), listed) {
            (_, 0) => self.reused,
            (true, _) if self.test_binaries > 0 => add(self.reused, reused),
            _ => reused,
        };
        merge(&mut self.build, r);
        self.test_binaries += listed;
    }

    /// `None` when no compile ran; else whether every reading was taken.
    pub fn state(&self) -> Option<&'static str> {
        let phases = [self.tools, self.build];
        phases.iter().any(Option::is_some).then(|| {
            let whole = phases
                .iter()
                .flatten()
                .all(|r| r.written.is_some() && r.dir_growth.is_some())
                && (self.build.is_none() || self.test_binaries > 0);
            if whole {
                "read"
            } else {
                "unreadable"
            }
        })
    }

    /// The test binaries the builds linked; `None` when no build listed one or which were
    /// reused cannot be told.
    pub fn linked(&self) -> Option<u64> {
        self.test_binaries.checked_sub(self.reused()?)
    }

    /// The test binaries the builds found already linked; `None` as for [`Compile::linked`].
    pub fn reused(&self) -> Option<u64> {
        self.reused.filter(|_| self.test_binaries > 0)
    }
}

/// The paths of the test binaries `cargo test --no-run` listed, linked by it or not.
pub fn executables(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Executable "))
        .filter_map(|l| l.strip_suffix(')')?.rsplit_once('(').map(|(_, p)| p))
        .collect()
}

/// `after - before`; `None` when either is unread or the later reading is smaller.
fn delta(before: Option<u64>, after: Option<u64>) -> Option<u64> {
    after?.checked_sub(before?)
}

/// Runs `f`; when `on`, also reads the bytes the trial's cgroup wrote and the growth of
/// `<tree>/target/debug` across it.
pub fn metered<W: World, R>(w: &W, on: bool, tree: &Path, f: impl FnOnce() -> R) -> (R, Reading) {
    if !on {
        return (f(), Reading::default());
    }
    let dir = tree.join("target").join("debug");
    let (w0, d0) = (w.written_bytes(), w.dir_bytes(&dir));
    let r = f();
    let (w1, d1) = (w.written_bytes(), w.dir_bytes(&dir));
    (
        r,
        Reading {
            written: delta(w0, w1),
            dir_growth: delta(d0, d1),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(twzrs71)]
    #[test]
    fn a_reading_that_could_not_be_taken_stays_unread_across_phases() {
        let some = Reading {
            written: Some(5),
            dir_growth: Some(2),
        };
        let none = Reading {
            written: None,
            dir_growth: Some(1),
        };
        assert_eq!(
            some.plus(some),
            Reading {
                written: Some(10),
                dir_growth: Some(4)
            }
        );
        assert_eq!(
            some.plus(none),
            Reading {
                written: None,
                dir_growth: Some(3)
            }
        );
    }

    #[test_id(t8zrxxi)]
    #[test]
    fn a_counter_that_went_backwards_is_unread_not_zero() {
        assert_eq!(delta(Some(5), Some(9)), Some(4));
        assert_eq!(delta(Some(5), Some(5)), Some(0));
        assert_eq!(
            (
                delta(Some(9), Some(5)),
                delta(None, Some(5)),
                delta(Some(5), None)
            ),
            (None, None, None)
        );
    }

    #[test_id(tuo6n1j)]
    #[test]
    fn only_executable_lines_are_test_binaries_and_the_reused_ones_are_not_linked() {
        let out = "   Compiling a\n  Executable unittests src/lib.rs (target/debug/deps/a-1)\n  Executable tests/it.rs (target/debug/deps/it-2)\n    Finished";
        assert_eq!(
            executables(out),
            ["target/debug/deps/a-1", "target/debug/deps/it-2"]
        );
        let mut c = Compile::default();
        assert_eq!(c.state(), None);
        c.add_build(
            Reading {
                written: Some(1),
                dir_growth: Some(1),
            },
            "build ok",
            Some(0),
        );
        assert_eq!((c.state(), c.linked()), (Some("unreadable"), None));
        let none = Reading::default();
        c.add_build(none, out, Some(1));
        assert_eq!((c.linked(), c.reused()), (Some(1), Some(1)));
        c.add_build(none, out, None);
        assert_eq!((c.linked(), c.reused()), (None, None));
    }
}
