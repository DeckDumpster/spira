//! A [`RefBus`] on a test's throwaway broker.

use std::path::Path;
use std::sync::Arc;

use crate::refs::RefBus;
use crate::{Options, Publisher};

impl RefBus {
    /// On the broker at `socket`, its connect waited for, not timed.
    pub fn on_socket(socket: &Path, name: &'static str) -> RefBus {
        let socket = socket.to_path_buf();
        RefBus::with(move || {
            let mut options = Options::new(
                &socket,
                Arc::new(ports::VirtualClock::new(0)),
                Box::new(ports::SeededRng::new(1)),
            );
            options.connect_deadline = std::time::Duration::from_secs(3600); // clock-safe: caps the wait for the broker's connack
            Publisher::with(name, options)
        })
    }
}
