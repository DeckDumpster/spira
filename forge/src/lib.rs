/// A line for the caller's stderr: the binary prints it, an in-process caller reads it from
/// [`client::Reply::err`]. Kept per thread, because one verb runs on one thread.
#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
macro_rules! warn {
    ($($t:tt)*) => {
        $crate::diag::push(format!($($t)*))
    };
}

pub mod app_jwt;
pub mod client;
pub mod cmds;
pub mod diag;
pub mod finished;
pub mod fork_scan;
pub mod ports;
pub mod real;
pub mod spend;
pub mod telemetry;
pub mod time;
pub mod webhook;
pub mod zipread;

#[cfg(test)]
mod tests;
