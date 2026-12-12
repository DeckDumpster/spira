//! One subscriber's single broker connection. [`core`] decides what is delivered and is pure;
//! [`run`] drives it over MQTT and the control socket, and [`client`] is the command side.
//! [`mcp`] is the channel into the Concierge session, which [`transcript`] acks from.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod cli;
pub mod client;
pub mod core;
mod ended;
pub mod mcp;
pub mod protocol;
mod render;
pub mod run;
pub mod session_start;
pub mod transcript;
