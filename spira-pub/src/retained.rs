//! The broker's retained values under one filter, held in process and kept current by one
//! subscription. What cannot be vouched for is refused: until the retained burst has ended, and
//! from the moment the broker is lost.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use ports::{Rng, SeededRng};
use rumqttc::{Client, ConnectionError, Event, MqttOptions, Packet, QoS, Transport};

use crate::link::{nothing_listening, sleep_until_readable, wait_out_refusal};
use crate::{configured_seed, configured_socket, SocketWatch, CONNECT_DEADLINE, MAX_PAYLOAD};

/// The pause between tries of a broker whose socket has not appeared again.
const RETRY: Duration = Duration::from_secs(5);

/// Topic to payload.
pub type Values = BTreeMap<String, Vec<u8>>;

#[derive(Default)]
struct View {
    synced: bool,
    why: String,
    values: Values,
}

#[derive(Default)]
struct Shared {
    view: Mutex<View>,
    changed: Condvar,
}

impl Shared {
    fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn change(&self, f: impl FnOnce(&mut View)) {
        f(&mut self.view());
        self.changed.notify_all();
    }
}

pub struct Retained {
    shared: Arc<Shared>,
}

impl Retained {
    /// Subscribes to `filter` from a thread of its own, which lives as long as the process.
    /// `client_id` must be one no other client of the broker has.
    pub fn on(socket: &Path, filter: &str, client_id: &str) -> Result<Retained, String> {
        let shared = Arc::new(Shared::default());
        let (held, socket, filter, client_id) = (
            shared.clone(),
            socket.to_path_buf(),
            filter.to_string(),
            client_id.to_string(),
        );
        std::thread::Builder::new()
            .name("retained-mirror".into())
            .spawn(move || listen(&socket, &filter, &client_id, &held))
            .map_err(|e| format!("cannot start the retained mirror: {e}"))?;
        Ok(Retained { shared })
    }

    /// [`on`](Retained::on) the broker `cfg` names, as a client called `name` and made unique.
    pub fn configured(
        filter: &str,
        name: &str,
        cfg: &dyn Fn(&str) -> Result<String, String>,
    ) -> Result<Retained, String> {
        let socket = configured_socket(cfg).map_err(|e| e.to_string())?;
        let seed = configured_seed(cfg, &ports::os_seed).map_err(|e| e.to_string())?;
        // The broker drops the older of two clients sharing an id.
        Retained::on(
            Path::new(&socket),
            filter,
            &format!(
                "{name}-{}-{:016x}",
                std::process::id(),
                SeededRng::new(seed).next_u64()
            ),
        )
    }

    /// The values, waiting at most `wait` for the retained burst to end.
    pub fn values(&self, wait: Duration) -> Result<Values, String> {
        self.wait_for(wait, |_| true)
    }

    /// [`values`](Retained::values) once they satisfy `until`.
    pub fn wait_for(
        &self,
        wait: Duration,
        until: impl Fn(&Values) -> bool,
    ) -> Result<Values, String> {
        let view = self.shared.view();
        let (view, _) = self
            .shared
            .changed
            .wait_timeout_while(view, wait, |v| !(v.synced && until(&v.values)))
            .unwrap_or_else(|e| e.into_inner());
        if !view.synced {
            return Err(format!(
                "the broker's retained values are not mirrored: {}",
                view.why
            ));
        }
        if !until(&view.values) {
            return Err("the mirrored values did not come to what was waited for".into());
        }
        Ok(view.values.clone())
    }

    /// Returns once the broker is not mirrored, or after `wait`.
    pub fn wait_lost(&self, wait: Duration) {
        let view = self.shared.view();
        drop(
            self.shared
                .changed
                .wait_timeout_while(view, wait, |v| v.synced),
        );
    }
}

/// What `filter` holds now, over a connection of its own that ends with the call; `wait` bounds
/// each message's arrival. `client_id` as for [`Retained::on`].
pub fn snapshot(
    socket: &Path,
    filter: &str,
    client_id: &str,
    wait: Duration,
) -> Result<Values, String> {
    let shared = Shared::default();
    let ended = session(socket, filter, client_id, &shared, Some(wait));
    let view = shared.view();
    if !view.synced {
        return Err(format!(
            "the broker's retained values were not read: {}",
            ended.why
        ));
    }
    Ok(view.values.clone())
}

fn listen(socket: &Path, filter: &str, client_id: &str, shared: &Shared) {
    let mut watch = SocketWatch::new(socket);
    // Whether the broker's socket has just appeared, so a refusal is a not-yet.
    let mut announced = false;
    let mut said = None;
    loop {
        // Unarmed, the next try is a [`RETRY`] away.
        if let Err(why) = watch.arm() {
            if said.as_ref() != Some(&why) {
                eprintln!("spira-pub: {why}; the broker is tried again on a timer");
                said = Some(why);
            }
        }
        watch.drain();
        let attempt = |_| {
            let ended = session(socket, filter, client_id, shared, None);
            if ended.refused {
                Err(ended)
            } else {
                Ok(ended)
            }
        };
        let ended = wait_out_refusal(announced, CONNECT_DEADLINE, attempt, |_| true)
            .unwrap_or_else(|refused| refused);
        let was_up = shared.view().synced;
        shared.change(|v| {
            *v = View {
                why: ended.why,
                ..View::default()
            };
        });
        // Once at once, in case only this connection went.
        announced = false;
        if !was_up {
            sleep_until_readable([watch.fd(), None], Some(RETRY));
            announced = watch.drain();
        }
    }
}

/// Why a connection ended.
struct Ended {
    why: String,
    refused: bool,
}

/// One connection, from the attempt to its end: its loss, or with `once` the end of the retained
/// burst, each message awaited that long at most.
fn session(
    socket: &Path,
    filter: &str,
    client_id: &str,
    shared: &Shared,
    once: Option<Duration>,
) -> Ended {
    let ended = |why: String| Ended {
        why,
        refused: false,
    };
    let Some(path) = socket.to_str() else {
        return ended(format!(
            "the broker's socket path {} is not UTF-8",
            socket.display()
        ));
    };
    let mut options = MqttOptions::new(client_id, path, 0);
    options.set_transport(Transport::Unix);
    options.set_keep_alive(Duration::ZERO);
    // Room for the topic and its header beside the payload.
    options.set_max_packet_size(MAX_PAYLOAD * 2, MAX_PAYLOAD * 2);
    let (client, mut connection) = Client::new(options, 8);
    match connection.recv_timeout(CONNECT_DEADLINE) {
        Ok(Ok(Event::Incoming(Packet::ConnAck(_)))) => {}
        other => {
            let refused =
                matches!(&other, Ok(Err(ConnectionError::Io(io))) if nothing_listening(io));
            return Ended {
                why: format!("no connection to the broker: {other:?}"),
                refused,
            };
        }
    }
    // The broker works through one connection in order, so what `filter` holds is sent ahead of
    // a marker published after the subscriptions.
    let end = format!("mirror/{client_id}");
    let asked = client
        .try_subscribe(filter, QoS::AtLeastOnce)
        .and_then(|()| client.try_subscribe(end.as_str(), QoS::AtLeastOnce))
        .and_then(|()| client.try_publish(end.as_str(), QoS::AtLeastOnce, false, "end"));
    if let Err(e) = asked {
        return ended(format!("cannot subscribe to the broker: {e}"));
    }
    loop {
        let next = match once {
            Some(wait) => connection.recv_timeout(wait).map_err(|e| format!("{e:?}")),
            None => connection.recv().map_err(|e| format!("{e:?}")),
        };
        match next {
            Ok(Ok(Event::Incoming(Packet::Publish(p)))) if p.topic == end => {
                shared.change(|v| v.synced = true);
                if once.is_some() {
                    return ended(String::new());
                }
            }
            Ok(Ok(Event::Incoming(Packet::Publish(p)))) => shared.change(|v| {
                // An empty payload is a clearing.
                if p.payload.is_empty() {
                    v.values.remove(&p.topic);
                } else {
                    v.values.insert(p.topic.clone(), p.payload.to_vec());
                }
            }),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return ended(format!("lost the broker: {e}")),
            Err(e) => return ended(format!("lost the broker: {e}")),
        }
    }
}
