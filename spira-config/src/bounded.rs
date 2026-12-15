//! A subprocess that must answer within a deadline, and the tally of the programs this process
//! starts: the provider SDK's, which a registered executor builds against, so a provider and the
//! runtime it runs beside behave alike.

pub use spira_provider_sdk::bounded::*;

// Exception to law-a-unit-test-calls-no-binary: spawning a process is the code under test.
#[cfg(test)]
mod tests;
