//! A throwaway MQTT broker: the PATH `mosquitto`, running the shipped config on a socket in its
//! own [`TempDir`]. A missing `mosquitto` panics; a test that needs one never skips.

use std::collections::VecDeque;
use std::net::Shutdown;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::{ChildGuard, TempDir};
use spira_test_support::shared::{pidfd, readable};

/// The config install renders for `spira-broker.service`.
const TEMPLATE: &str = include_str!("../../systemd/mosquitto.conf");
const PERSISTENCE_ON: &str = "persistence true";
const SOCKET_SLOT: &str = "@SPIRA_BROKER_SOCKET@";
/// Bounds each wait on the broker, so a broken one fails the test instead of hanging it.
const FAILSAFE: Duration = Duration::from_secs(30);
/// How long [`retained`] hears nothing before it asks for its end marker again.
const POLL: Duration = Duration::from_millis(50);
/// Marks the end of what [`retained`] reads.
const END_TOPIC: &str = "testkit/end";

/// One `mosquitto` process running a config the caller placed; killed when dropped.
pub struct Process {
    child: ChildGuard,
    socket: Option<PathBuf>,
}

impl Process {
    /// Starts it in `dir` and returns once it reports ready (`sd_notify`), by which time its
    /// listener accepts. Panics as soon as it exits without reporting, naming its exit status;
    /// its own stderr is inherited, so the reason is in the test's output.
    pub fn start(dir: &Path, conf: &Path) -> Process {
        let notify_path = dir.join("n");
        let _ = std::fs::remove_file(&notify_path);
        let notify = UnixDatagram::bind(&notify_path).expect("bind the readiness socket");
        let mut command = Command::new("mosquitto");
        command
            .arg("-c")
            .arg(conf)
            .current_dir(dir)
            .env("NOTIFY_SOCKET", &notify_path)
            .stdin(Stdio::null());
        let listening = std::fs::read_to_string(dir.join(conf))
            .expect("read the broker config")
            .lines()
            .find_map(|l| l.strip_prefix("listener 0 "))
            .map(|socket| dir.join(socket.trim()));
        let mut process = Process {
            child: ChildGuard::spawn(&mut command),
            socket: listening,
        };
        let exit = pidfd(process.child.id()).expect("mosquitto is not reaped yet");
        if !process.reported_ready(&notify, &exit) {
            panic!(
                "mosquitto exited before it reported ready: {}",
                process.child.wait()
            );
        }
        process
    }

    /// Whether it became ready; false once it has exited instead.
    #[cfg(target_os = "linux")]
    fn reported_ready(&self, notify: &UnixDatagram, exit: &OwnedFd) -> bool {
        let [said, exited] = readable([notify.as_raw_fd(), exit.as_raw_fd()], FAILSAFE);
        if !said && exited {
            return false;
        }
        assert!(said, "mosquitto never reported ready in {FAILSAFE:?}");
        let mut buf = [0u8; 64];
        let n = notify
            .recv(&mut buf)
            .expect("read the readiness notification");
        assert_eq!(&buf[..n], b"READY=1", "mosquitto's first notification");
        true
    }

    /// Whether it became ready; false once it has exited instead. Built without systemd it
    /// notifies nobody, so its listener is asked.
    #[cfg(not(target_os = "linux"))]
    fn reported_ready(&self, _notify: &UnixDatagram, exit: &OwnedFd) -> bool {
        let deadline = crate::Deadline::after(FAILSAFE);
        let listens = |socket: &PathBuf| UnixStream::connect(socket).is_ok();
        while !self.socket.as_ref().is_some_and(listens) {
            deadline.left("mosquitto never listened");
            if readable([exit.as_raw_fd()], POLL)[0] {
                return false;
            }
        }
        true
    }

    fn listening(&self) -> &Path {
        self.socket
            .as_deref()
            .expect("a CONNECT needs a `listener 0 <socket>` line in the config")
    }

    /// SIGTERM and a clean exit, which is when a persisting broker writes its database. The
    /// config must have a Unix-socket listener.
    pub fn stop_clean(mut self) {
        // Readiness is reported before the main loop sets its run flag, which overwrites a
        // SIGTERM that landed first; an answered CONNECT comes from inside the loop.
        answered(self.listening());
        let exit = pidfd(self.child.id()).expect("mosquitto is not reaped yet");
        // SAFETY: a plain signal(2) to a child this value has not reaped, so the pid is its own.
        assert_eq!(
            unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) },
            0,
            "signal mosquitto"
        );
        assert!(
            readable([exit.as_raw_fd()], FAILSAFE)[0],
            "mosquitto ignored SIGTERM for {FAILSAFE:?}"
        );
        let status = self.child.wait();
        assert!(status.success(), "mosquitto did not exit cleanly: {status}");
    }
}

/// Returns once the broker on `socket` has answered a CONNECT, however slow up to the failsafe.
pub fn answered(socket: &Path) {
    use rumqttc::{Client, Event, MqttOptions, Packet, Transport};
    let socket = socket.to_str().expect("a UTF-8 socket path");
    let mut options = MqttOptions::new(client_id(), socket, 0);
    options.set_transport(Transport::Unix);
    options.set_keep_alive(Duration::ZERO);
    let (_client, mut connection) = Client::new(options, 1);
    // The client gives a connect up after 5 s of its own unless told otherwise.
    let mut network = connection.eventloop.network_options();
    network.set_connection_timeout(FAILSAFE.as_secs());
    connection.eventloop.set_network_options(network);
    loop {
        match connection.recv_timeout(FAILSAFE) {
            Ok(Ok(Event::Incoming(Packet::ConnAck(_)))) => return,
            Ok(Ok(_)) => {}
            other => panic!("the broker never answered a CONNECT: {other:?}"),
        }
    }
}

/// A subscriber that owes nothing to the library that publishes.
pub struct Subscriber {
    link: Link,
    early: VecDeque<Delivered>,
}

enum Link {
    V3(rumqttc::Client, Box<rumqttc::Connection>),
    /// The client is held because dropping it ends the connection.
    V5(
        #[allow(dead_code)] rumqttc::v5::Client,
        Box<rumqttc::v5::Connection>,
    ),
}

/// One delivered message.
#[derive(Debug)]
pub struct Delivered {
    pub topic: String,
    pub payload: Vec<u8>,
    pub retain: bool,
    /// Empty over MQTT 3.1.1, which has none.
    pub user_properties: Vec<(String, String)>,
    /// Seconds left before the broker drops it; `None` never.
    pub expires_in_s: Option<u32>,
}

impl From<rumqttc::Publish> for Delivered {
    fn from(p: rumqttc::Publish) -> Delivered {
        Delivered {
            topic: p.topic,
            payload: p.payload.to_vec(),
            retain: p.retain,
            user_properties: Vec::new(),
            expires_in_s: None,
        }
    }
}

impl From<rumqttc::v5::mqttbytes::v5::Publish> for Delivered {
    fn from(p: rumqttc::v5::mqttbytes::v5::Publish) -> Delivered {
        let topic = String::from_utf8_lossy(&p.topic).into_owned();
        let properties = p.properties.unwrap_or_default();
        Delivered {
            topic,
            payload: p.payload.to_vec(),
            retain: p.retain,
            user_properties: properties.user_properties,
            expires_in_s: properties.message_expiry_interval,
        }
    }
}

fn client_id() -> String {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    format!(
        "sub-{}",
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

impl Subscriber {
    /// Subscribes to `filters` over MQTT 3.1.1 and returns once the broker has acknowledged
    /// them all, so nothing published afterwards is missed.
    pub fn to(socket: &Path, filters: &[&str]) -> Subscriber {
        use rumqttc::{Client, Event, MqttOptions, Packet, QoS, Transport};
        let mut options = MqttOptions::new(
            client_id(),
            socket.to_str().expect("a UTF-8 socket path"),
            0,
        );
        options.set_transport(Transport::Unix);
        options.set_keep_alive(Duration::ZERO);
        let (client, mut connection) = Client::new(options, 64);
        for f in filters {
            client
                .subscribe(*f, QoS::AtLeastOnce)
                .expect("queue the subscription");
        }
        let mut acked = 0;
        let mut early = VecDeque::new();
        while acked < filters.len() {
            match connection.recv_timeout(FAILSAFE) {
                Ok(Ok(Event::Incoming(Packet::SubAck(_)))) => acked += 1,
                Ok(Ok(Event::Incoming(Packet::Publish(p)))) => early.push_back(p.into()),
                Ok(Ok(_)) => {}
                other => panic!("the broker never acknowledged the subscription: {other:?}"),
            }
        }
        Subscriber {
            link: Link::V3(client, Box::new(connection)),
            early,
        }
    }

    /// [`to`](Subscriber::to) over MQTT 5, so each message arrives with its user properties.
    pub fn to_v5(socket: &Path, filters: &[&str]) -> Subscriber {
        use rumqttc::v5::mqttbytes::v5::Packet;
        use rumqttc::v5::mqttbytes::QoS;
        use rumqttc::v5::{Client, Event, MqttOptions};
        let mut options = MqttOptions::new(
            client_id(),
            socket.to_str().expect("a UTF-8 socket path"),
            0,
        );
        options.set_transport(rumqttc::Transport::Unix);
        let (client, mut connection) = Client::new(options, 64);
        for f in filters {
            client
                .subscribe(*f, QoS::AtLeastOnce)
                .expect("queue the subscription");
        }
        let mut acked = 0;
        let mut early = VecDeque::new();
        while acked < filters.len() {
            match connection.recv_timeout(FAILSAFE) {
                Ok(Ok(Event::Incoming(Packet::SubAck(_)))) => acked += 1,
                Ok(Ok(Event::Incoming(Packet::Publish(p)))) => early.push_back(p.into()),
                Ok(Ok(_)) => {}
                other => panic!("the broker never acknowledged the subscription: {other:?}"),
            }
        }
        Subscriber {
            link: Link::V5(client, Box::new(connection)),
            early,
        }
    }

    /// The next message, or `None` when none arrives within `cap`.
    pub fn recv_within(&mut self, cap: Duration) -> Option<Delivered> {
        use rumqttc::v5::mqttbytes::v5::Packet as Packet5;
        use rumqttc::v5::Event as Event5;
        use rumqttc::{Event, Packet};
        if let Some(delivered) = self.early.pop_front() {
            return Some(delivered);
        }
        let end = std::time::Instant::now() + cap;
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            match &mut self.link {
                Link::V3(_, connection) => match connection.recv_timeout(left) {
                    Ok(Ok(Event::Incoming(Packet::Publish(p)))) => return Some(p.into()),
                    Ok(Ok(_)) => {}
                    Err(rumqttc::RecvTimeoutError::Timeout) => return None,
                    other => panic!("no message arrived: {other:?}"),
                },
                Link::V5(_, connection) => match connection.recv_timeout(left) {
                    Ok(Ok(Event5::Incoming(Packet5::Publish(p)))) => return Some(p.into()),
                    Ok(Ok(_)) => {}
                    Err(rumqttc::v5::RecvTimeoutError::Timeout) => return None,
                    other => panic!("no message arrived: {other:?}"),
                },
            }
        }
    }

    /// The next message; panics when none arrives.
    pub fn recv(&mut self) -> Delivered {
        self.recv_within(FAILSAFE)
            .unwrap_or_else(|| panic!("no message arrived within {FAILSAFE:?}"))
    }
}

/// Publishes each `(topic, payload)` retained at QoS 1 and returns once the broker has
/// acknowledged them all.
pub fn retain(socket: &Path, values: &[(String, String)]) {
    use rumqttc::{Client, Event, MqttOptions, Packet, QoS, Transport};
    let mut options = MqttOptions::new(
        client_id(),
        socket.to_str().expect("a UTF-8 socket path"),
        0,
    );
    options.set_transport(Transport::Unix);
    options.set_keep_alive(Duration::ZERO);
    // Room for every request: they are all queued before the connection is first polled.
    let (client, mut connection) = Client::new(options, values.len() + 1);
    for (topic, payload) in values {
        client
            .publish(topic.as_str(), QoS::AtLeastOnce, true, payload.as_str())
            .expect("queue the publish");
    }
    let mut acked = 0;
    while acked < values.len() {
        match connection.recv_timeout(FAILSAFE) {
            Ok(Ok(Event::Incoming(Packet::PubAck(_)))) => acked += 1,
            Ok(Ok(_)) => {}
            other => panic!(
                "the broker acknowledged {acked} of {} publishes: {other:?}",
                values.len()
            ),
        }
    }
}

/// What a subscriber arriving now is handed for `filter`: each retained `(topic, payload)`.
pub fn retained(socket: &Path, filter: &str) -> Vec<(String, String)> {
    use rumqttc::{Event, Packet, QoS, RecvTimeoutError};
    let Subscriber { link, mut early } = Subscriber::to(socket, &[filter]);
    let Link::V3(client, mut connection) = link else {
        unreachable!("Subscriber::to speaks 3.1.1")
    };
    // The broker works through one connection in order, so what `filter` holds is sent
    // ahead of a marker published and subscribed to after its acknowledgement.
    client
        .publish(END_TOPIC, QoS::AtLeastOnce, true, "end")
        .expect("queue the end marker");
    let ask_for_marker = || {
        client
            .subscribe(END_TOPIC, QoS::AtLeastOnce)
            .expect("queue the end subscription")
    };
    ask_for_marker();
    let mut held = Vec::new();
    let mut deadline = std::time::Instant::now() + FAILSAFE;
    loop {
        let got: Delivered = match early.pop_front() {
            Some(delivered) => delivered,
            None => match connection.recv_timeout(POLL) {
                Ok(Ok(Event::Incoming(Packet::Publish(p)))) => p.into(),
                Ok(Ok(_)) => continue,
                // A broker whose queue for this client is full drops the marker with the rest.
                // Asking again is safe: it still queues behind whatever the broker holds.
                Err(RecvTimeoutError::Timeout) if std::time::Instant::now() < deadline => {
                    ask_for_marker();
                    continue;
                }
                other => panic!("the end marker never arrived: {other:?}"),
            },
        };
        if got.topic == END_TOPIC {
            return held;
        }
        held.push((
            got.topic,
            String::from_utf8_lossy(&got.payload).into_owned(),
        ));
        deadline = std::time::Instant::now() + FAILSAFE;
    }
}

/// A path at `socket` to `broker` on which each connection is carried only after `delay`.
pub fn slow_path(broker: &Path, socket: &Path, delay: Duration) {
    let listener = UnixListener::bind(socket).expect("bind the slow path");
    let broker = broker.to_path_buf();
    std::thread::spawn(move || {
        for client in listener.incoming().map_while(Result::ok) {
            let broker = broker.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay); // clock-safe: the lateness under test, set against a real socket deadline; each outcome is then waited on by signal
                let server = UnixStream::connect(&broker).expect("reach the broker");
                let (mut up_from, mut up_to) = (
                    client.try_clone().expect("clone the client"),
                    server.try_clone().expect("clone the server"),
                );
                // A client that gave up while the connection waited ends either copy with an error.
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut up_from, &mut up_to);
                    let _ = up_to.shutdown(Shutdown::Write);
                });
                let (mut down_from, mut down_to) = (server, client);
                let _ = std::io::copy(&mut down_from, &mut down_to);
                let _ = down_to.shutdown(Shutdown::Write);
            });
        }
    });
}

pub struct Broker {
    child: Option<Process>,
    socket: PathBuf,
    dir: TempDir,
}

impl Broker {
    /// A running broker that keeps its data in memory: it has answered a CONNECT by the time this
    /// returns, and nothing it holds touches the disk.
    pub fn up() -> Broker {
        Broker::start_with(true)
    }

    /// [`up`](Broker::up) with the shipped persistence, for a test of what a clean stop keeps.
    pub fn up_persisting() -> Broker {
        Broker::start_with(false)
    }

    fn start_with(in_memory: bool) -> Broker {
        let dir = TempDir::new("mq");
        let socket = dir.join("s");
        assert!(
            TEMPLATE.contains(SOCKET_SLOT),
            "the shipped broker config names no {SOCKET_SLOT}"
        );
        let mut conf = TEMPLATE.replace(SOCKET_SLOT, &socket.display().to_string());
        if in_memory {
            assert!(
                conf.contains(PERSISTENCE_ON),
                "the shipped broker config has no `{PERSISTENCE_ON}` line"
            );
            conf = conf.replace(PERSISTENCE_ON, "persistence false");
        }
        std::fs::write(dir.join("mosquitto.conf"), conf).expect("write the broker config");
        let mut broker = Broker {
            child: None,
            socket,
            dir,
        };
        broker.start();
        broker
    }

    /// The socket it listens on, the same one across [`restart`](Broker::restart).
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// [`retained`] on this broker's socket.
    pub fn retained(&self, filter: &str) -> Vec<(String, String)> {
        retained(&self.socket, filter)
    }

    fn start(&mut self) {
        assert!(self.child.is_none(), "the broker is already running");
        let process = Process::start(&self.dir, &self.dir.join("mosquitto.conf"));
        // Ready precedes the main loop; a loaded host's gap must not count against a client's deadline.
        answered(process.listening());
        self.child = Some(process);
    }

    /// Kills the broker: a killed broker writes nothing, so every retained value is gone with it.
    pub fn stop(&mut self) {
        self.child = None;
    }

    /// A clean stop (SIGTERM, as systemd restarts it) and a start on the same socket: what the
    /// broker persists comes back.
    pub fn restart_clean(&mut self) {
        self.child
            .take()
            .expect("the broker is running")
            .stop_clean();
        self.start();
    }

    /// A new broker process on the same socket after a kill, holding no state.
    pub fn restart(&mut self) {
        self.stop();
        self.start();
    }
}
