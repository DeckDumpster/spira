//! What every long-lived client of the broker shares: how one connection is made, and how a
//! thread sleeps between brokers.

use std::io::ErrorKind;
use std::os::fd::RawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use rumqttc::v5;
use rumqttc::Transport;

use crate::MAX_PAYLOAD;

const MAX_PACKET: usize = MAX_PAYLOAD + (4 << 10);
/// rumqttc's MQTT 5 client has no way to turn keep-alive off, so this is long. It is not the longest
/// the wire holds: mosquitto 2.0 files a client under the second its time runs out, in a ring as long
/// as the longest time, and at the longest that is the second just past, so it drops the client.
const V5_KEEP_ALIVE: Duration = Duration::from_secs(u16::MAX as u64 / 2);
/// Between connects while a broker that has just made its socket is not yet listening on it.
pub const LISTEN_PAUSE: Duration = Duration::from_millis(5);

/// Why a connection was not made or ended: the failure's text, and whether nothing was listening.
pub struct Lost {
    pub why: String,
    pub refused: bool,
}

impl Lost {
    fn from_v5(e: v5::ConnectionError) -> Lost {
        let refused = matches!(&e, v5::ConnectionError::Io(io) if nothing_listening(io));
        Lost {
            why: e.to_string(),
            refused,
        }
    }
}

/// Whether a connect's I/O error says nothing was listening on the socket.
pub fn nothing_listening(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound)
}

/// `attempt`, handed the time left of `deadline`. `announced` says the broker's socket
/// has just appeared, so a failure `refused` accepts is waited out until the deadline.
pub fn wait_out_refusal<T, E>(
    announced: bool,
    deadline: Duration,
    mut attempt: impl FnMut(Duration) -> Result<T, E>,
    refused: impl Fn(&E) -> bool,
) -> Result<T, E> {
    // Real time, not an injected clock: this bounds socket I/O, which virtual time never ends.
    let started = Instant::now();
    loop {
        match attempt(deadline.saturating_sub(started.elapsed())) {
            Err(e) if announced && refused(&e) && started.elapsed() < deadline => {
                std::thread::sleep(LISTEN_PAUSE)
            }
            other => return other,
        }
    }
}

/// `deadline` for a timeout that takes whole seconds: rounded up, since zero gives up at once.
fn whole_seconds(deadline: Duration) -> u64 {
    deadline.as_millis().div_ceil(1000).max(1) as u64
}

/// The options every MQTT 5 client of the broker connects with, over its socket at `path`.
pub fn options_v5(client_id: &str, path: &str, connect_deadline: Duration) -> v5::MqttOptions {
    let mut options = v5::MqttOptions::new(client_id, path, 0);
    options.set_transport(Transport::Unix);
    options.set_keep_alive(V5_KEEP_ALIVE);
    options.set_max_packet_size(Some(MAX_PACKET as u32));
    options.set_connection_timeout(whole_seconds(connect_deadline));
    options
}

/// Who is connecting.
pub struct Dial<'a> {
    pub client_id: &'a str,
    pub socket: &'a Path,
    /// The retained topic the broker sets to gone when this client's socket closes.
    pub will_topic: String,
    /// Requests the client holds ahead of the connection.
    pub capacity: usize,
    /// The most one connect takes.
    pub deadline: Duration,
}

impl Dial<'_> {
    fn path(&self) -> Result<&str, Lost> {
        self.socket.to_str().ok_or_else(|| Lost {
            why: format!("socket path {} is not UTF-8", self.socket.display()),
            refused: false,
        })
    }

    fn once_v5(
        &self,
        within: Duration,
        will_properties: &[(String, String)],
    ) -> Result<(v5::Client, v5::Connection), Lost> {
        use v5::mqttbytes::v5::{LastWill, LastWillProperties, Packet};
        let mut options = options_v5(self.client_id, self.path()?, self.deadline);
        let properties = LastWillProperties {
            delay_interval: None,
            payload_format_indicator: None,
            message_expiry_interval: None,
            content_type: None,
            response_topic: None,
            correlation_data: None,
            user_properties: will_properties.to_vec(),
        };
        let will = LastWill::new(
            self.will_topic.clone(),
            gone().to_string(),
            v5::mqttbytes::QoS::AtLeastOnce,
            true,
            Some(properties),
        );
        options.set_last_will(will);
        let (client, mut connection) = v5::Client::new(options, self.capacity);
        match connection.recv_timeout(within) {
            Ok(Ok(v5::Event::Incoming(Packet::ConnAck(_)))) => Ok((client, connection)),
            Ok(Ok(other)) => Err(Lost {
                why: format!("expected CONNACK, got {other:?}"),
                refused: false,
            }),
            Ok(Err(e)) => Err(Lost::from_v5(e)),
            Err(e) => Err(Lost {
                why: format!("no CONNACK: {e:?}"),
                refused: false,
            }),
        }
    }

    /// A connection over MQTT 5 within [`Dial::deadline`], with `will_properties` as the last
    /// will's user properties. `announced` says the broker's socket has just appeared, so a
    /// refusal is waited out until the deadline.
    pub fn connect_v5(
        &self,
        announced: bool,
        will_properties: &[(String, String)],
    ) -> Result<(v5::Client, v5::Connection), Lost> {
        wait_out_refusal(
            announced,
            self.deadline,
            |within| self.once_v5(within, will_properties),
            |lost| lost.refused,
        )
    }
}

/// The value of a publisher or subscriber that is not there.
pub fn gone() -> serde_json::Value {
    serde_json::json!({"state": "gone"})
}

/// Sleeps until one of `fds` is readable or `timeout` passes; with no timeout, for as long as it
/// takes. `None` is ignored. An interrupted call only returns early, and a caller looks at its
/// state again.
pub fn sleep_until_readable(fds: [Option<RawFd>; 2], timeout: Option<Duration>) {
    let _ = poll_readable(fds, timeout);
}

/// [`sleep_until_readable`], saying which of `fds` is readable; neither after an interrupt.
pub fn poll_readable(
    fds: [Option<RawFd>; 2],
    timeout: Option<Duration>,
) -> std::io::Result<[bool; 2]> {
    // poll(2) ignores a negative descriptor.
    let mut fds = fds.map(|fd| libc::pollfd {
        fd: fd.unwrap_or(-1),
        events: libc::POLLIN,
        revents: 0,
    });
    let ms = timeout.map_or(-1, |t| i32::try_from(t.as_millis()).unwrap_or(i32::MAX));
    // SAFETY: `fds` is a live array of the length passed.
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } < 0 {
        let e = std::io::Error::last_os_error();
        return if e.kind() == std::io::ErrorKind::Interrupted {
            Ok([false; 2])
        } else {
            Err(e)
        };
    }
    Ok(fds.map(|fd| fd.revents & libc::POLLIN != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tc5orxl)]
    #[test]
    fn a_client_does_not_ask_for_the_longest_keep_alive_which_a_broker_ends_at_once() {
        let asked = options_v5("c", "s", Duration::from_secs(1)).keep_alive();
        assert!(asked >= Duration::from_secs(3600), "{asked:?}");
        assert!(
            asked < Duration::from_secs(u64::from(u16::MAX)),
            "{asked:?}"
        );
    }

    #[test_id(tz1g496)]
    #[test]
    fn a_connect_timeout_in_whole_seconds_is_never_shorter_than_the_deadline_nor_zero() {
        for (millis, seconds) in [(0, 1), (200, 1), (1000, 1), (1500, 2), (30_000, 30)] {
            assert_eq!(
                whole_seconds(Duration::from_millis(millis)),
                seconds,
                "{millis} ms"
            );
        }
    }
}
