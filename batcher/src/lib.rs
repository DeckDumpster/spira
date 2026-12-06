//! batcher — pure core only (sp-xr8rf). The IO seam that drives it with git, testenv-batch,
//! the forge and the bead store, and wires it into the queue in place of batch.sh's cut, is
//! a separate crate (sp-jzfog).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod attrib;
pub mod buildattr;
pub mod core;
pub mod drive;
pub mod evidence;

pub mod mender;
pub mod pathattr;
pub mod unitattr;

#[cfg(test)]
mod fork_fence {
    #[test_id(t16n7pc)]
    #[test]
    fn batcher_starts_no_spira_child_that_is_not_a_named_fork_edge() {
        let got = forge::fork_scan::scan(&testkit::manifest_dir().join("src"));
        assert!(got.is_empty(), "unmarked children:\n{}", got.join("\n"));
    }
}
