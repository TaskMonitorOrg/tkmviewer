// SPDX-License-Identifier: GPL-3.0-or-later

//! TCP live-session client.
//!
//! Runs on its own thread and drives the TaskMonitor session flow: connect,
//! send the Descriptor, request a session, ask the device to start
//! collecting, then read the data it streams. Since LibTaskMonitor v1.2.0
//! the device pushes the data sources on their own lane timers
//! (taskmonitor.conf) to the collectors that started collecting; there are no
//! more `Get*` requests to poll with. Since LibTaskMonitor v1.5.0 the
//! collector names the data sources it wants in `StartCollecting`; this
//! client asks for every source the device announces. Nothing is hard-coded
//! here except connection timeouts and the reconnect delay.
//!
//! # Protocol
//! 1. The client connects and sends a `collector::Message` of type
//!    `Descriptor` (its id seeds the session hash on the device).
//! 2. It sends `Request(CreateSession)`; the device answers with a
//!    `monitor::Message` of type `SetSession` carrying a `SessionInfo`
//!    (lane intervals and sources, keep-alive interval, core count, ...).
//! 3. The client sends `GetStartupData` once (data recorded at boot, when
//!    the device has it) and `StartCollecting`, whose data is a
//!    `collector::DataSources` listing every source of the three
//!    `SessionInfo` lanes ([`requested_sources`]). The device closes the
//!    connection if the list is missing or empty.
//! 4. The device then sends `Data` messages for each lane, including the
//!    `LogPackage`s of its system logger, which become
//!    [`ClientEvent::Sample`]s. The client only sends `KeepAlive` when idle,
//!    and `StopCollecting` when it is stopped.
//!
//! # See also
//! - TaskMonitor: <https://github.com/TaskMonitorOrg/taskmonitor>
//!   (`taskmonitor.conf` sets the lanes)
//! - [`crate::wire`] for the framing.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::proto::{
    Recipient, collector,
    collector::request::Type as Req,
    monitor,
    types::DataSourceType,
};
use crate::sample::{Sample, now_secs};
use crate::wire::{FrameDecoder, encode_frame, pack, to_monitor, unpack};

/// TaskMonitor's default TCP port.
pub const DEFAULT_PORT: u16 = 3357;
/// Time allowed for the TCP connect to each resolved address.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Write timeout on the socket.
const IO_TIMEOUT: Duration = Duration::from_secs(3);
/// Time the device has to answer `CreateSession`.
const SESSION_REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// Pause before reconnecting after a lost connection.
const RECONNECT_DELAY: Duration = Duration::from_secs(3);
/// Socket read timeout; also how often keep-alive and commands are checked.
const POLL_TICK: Duration = Duration::from_millis(50);
/// Extra silence tolerated beyond the longest lane interval before resetting.
const SILENCE_MARGIN: Duration = Duration::from_secs(5);

/// A TaskMonitor device to connect to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceTarget {
    /// Display name; also part of recorded session names.
    pub name: String,
    /// Host name or IP address.
    pub address: String,
    /// TCP port (default [`DEFAULT_PORT`]).
    pub port: u16,
}

impl Default for DeviceTarget {
    fn default() -> Self {
        Self {
            name: "device".into(),
            address: "192.168.0.2".into(),
            port: DEFAULT_PORT,
        }
    }
}

/// Settings for one client thread ([`spawn`]).
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Device to connect to.
    pub target: DeviceTarget,
    /// Reconnect after [`RECONNECT_DELAY`] when the connection is lost; each
    /// reconnect starts a new session.
    pub auto_reconnect: bool,
    /// Descriptor id sent to the device; it seeds the session hash.
    pub descriptor_id: String,
}

/// One update lane as announced by the device.
///
/// TaskMonitor groups its data sources in three lanes (fast, pace, slow),
/// each sent at its own interval from `taskmonitor.conf`.
#[derive(Debug, Clone)]
pub struct LaneInfo {
    /// `"fast"`, `"pace"` or `"slow"`.
    pub name: &'static str,
    /// Update interval; zero means the lane is off.
    pub interval: Duration,
    /// Data sources the device sends on each update.
    pub sources: Vec<DataSourceType>,
}

/// What the client thread reports, in order, to the sink given to [`spawn`].
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ClientEvent {
    /// A connection attempt is starting.
    Connecting {
        /// 1 for the first attempt, then counting reconnects.
        attempt: u32,
        /// Device being connected to.
        target: DeviceTarget,
    },
    /// TCP is up and the Descriptor was sent.
    Connected {
        /// Resolved address of the device.
        peer: SocketAddr,
    },
    /// The device accepted `CreateSession`; samples follow.
    SessionStarted {
        /// The device's `SessionInfo` reply.
        info: monitor::SessionInfo,
        /// Lanes decoded from `info` (see [`lanes_of`]).
        lanes: Vec<LaneInfo>,
        /// Device the session belongs to.
        target: DeviceTarget,
        /// Host time the session started, seconds since the epoch.
        started: u64,
    },
    /// A decoded data sample.
    Sample(Arc<Sample>),
    /// A `Status` reply from the device (request results, errors).
    Status(monitor::Status),
    /// The connection ended, by request or by error.
    Disconnected {
        /// Human-readable cause, shown in the status bar.
        reason: String,
    },
    /// The thread is about to exit; no more events follow.
    Finished,
}

/// Messages from the [`ClientHandle`] to its thread.
enum Command {
    /// Close the connection and end the thread.
    Stop,
}

/// Owner's handle to a client thread. Dropping it stops the client.
pub struct ClientHandle {
    /// Command channel to the thread.
    cmd: Sender<Command>,
    /// The thread, for [`is_finished`](Self::is_finished).
    join: Option<JoinHandle<()>>,
}

impl ClientHandle {
    /// Asks the client to disconnect; does not block. The thread sends
    /// [`ClientEvent::Disconnected`] and [`ClientEvent::Finished`] and exits.
    pub fn stop(&self) {
        let _ = self.cmd.send(Command::Stop);
    }

    /// Whether the client thread has exited.
    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(|j| j.is_finished())
    }
}

impl Drop for ClientHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts a client thread.
///
/// # Arguments
/// * `cfg` - Device and reconnect settings.
/// * `sink` - Called on the client thread for every [`ClientEvent`]; it
///   should only queue the event (e.g. send it on a channel) and return.
///
/// # Returns
/// The handle that stops the thread.
///
/// # Panics
/// If the OS refuses to create a thread.
pub fn spawn<F>(cfg: ClientConfig, sink: F) -> ClientHandle
where
    F: Fn(ClientEvent) + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let join = std::thread::Builder::new()
        .name(format!("tkm-client-{}", cfg.target.address))
        .spawn(move || run(cfg, rx, sink))
        .expect("spawn client thread");
    ClientHandle {
        cmd: tx,
        join: Some(join),
    }
}

/// How one connection ended.
enum Exit {
    /// The owner asked to stop.
    Stopped,
    /// The connection failed or was lost; the reason is given.
    Lost(String),
}

/// Client thread body: connects, runs the session, reconnects if asked.
///
/// # Arguments
/// * `cfg` - Device and reconnect settings.
/// * `rx` - Commands from the [`ClientHandle`].
/// * `sink` - Receives every event.
fn run<F: Fn(ClientEvent)>(cfg: ClientConfig, rx: Receiver<Command>, sink: F) {
    let mut attempt = 0;
    loop {
        attempt += 1;
        sink(ClientEvent::Connecting {
            attempt,
            target: cfg.target.clone(),
        });
        match connection(&cfg, &rx, &sink) {
            Exit::Stopped => {
                sink(ClientEvent::Disconnected {
                    reason: "disconnected by user".into(),
                });
                break;
            }
            Exit::Lost(reason) => sink(ClientEvent::Disconnected { reason }),
        }
        if !cfg.auto_reconnect {
            break;
        }
        match rx.recv_timeout(RECONNECT_DELAY) {
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    sink(ClientEvent::Finished);
}

/// An open TCP connection to the device.
struct Conn {
    /// The socket (read timeout [`POLL_TICK`]).
    stream: TcpStream,
    /// When something was last sent, for keep-alive timing.
    last_tx: Instant,
}

impl Conn {
    /// Sends one envelope as a frame.
    ///
    /// # Errors
    /// A message for the status bar when encoding or writing fails.
    fn send_env(&mut self, env: &crate::proto::Envelope) -> Result<(), String> {
        let frame = encode_frame(env).map_err(|e| e.to_string())?;
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("send failed: {e}"))?;
        self.last_tx = Instant::now();
        Ok(())
    }

    /// Sends a `collector::Request` of type `t` (its id is the type name).
    ///
    /// # Errors
    /// As [`send_env`](Self::send_env).
    fn request(&mut self, t: Req) -> Result<(), String> {
        self.send_request(t, None)
    }

    /// Sends `StartCollecting` with the data sources to receive.
    ///
    /// # Arguments
    /// * `sources` - `DataSourceType` values, as [`requested_sources`]
    ///   returns them.
    ///
    /// # Errors
    /// As [`send_env`](Self::send_env).
    fn start_collecting(&mut self, sources: &[i32]) -> Result<(), String> {
        let data = pack(&collector::DataSources { sources: sources.to_vec() });
        self.send_request(Req::StartCollecting, Some(data))
    }

    /// Sends a `collector::Request` of type `t` with optional request data.
    ///
    /// # Errors
    /// As [`send_env`](Self::send_env).
    fn send_request(&mut self, t: Req, data: Option<prost_types::Any>) -> Result<(), String> {
        let id = t.as_str_name().to_string();
        self.send_env(&to_monitor(&collector::Request {
            id,
            r#type: t as i32,
            data,
        }))
    }
}

/// Resolves the target and connects to the first address that answers.
///
/// # Arguments
/// * `target` - Device to connect to.
///
/// # Returns
/// The connected stream and the address it reached.
///
/// # Errors
/// A message naming the resolve failure or the last connect failure.
fn open(target: &DeviceTarget) -> Result<(TcpStream, SocketAddr), String> {
    let addrs: Vec<SocketAddr> = (target.address.as_str(), target.port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {}: {e}", target.address))?
        .collect();
    let mut last_err = format!("no address for {}", target.address);
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(s) => return Ok((s, addr)),
            Err(e) => last_err = format!("connect to {addr} failed: {e}"),
        }
    }
    Err(last_err)
}

/// Decodes the three lanes of a `SessionInfo`.
///
/// # Arguments
/// * `info` - The device's session reply.
///
/// # Returns
/// Fast, pace and slow lanes in that order. Unknown source numbers are
/// dropped; disabled lanes are kept with their zero interval.
pub fn lanes_of(info: &monitor::SessionInfo) -> Vec<LaneInfo> {
    let conv = |v: &[i32]| -> Vec<DataSourceType> {
        v.iter().filter_map(|s| DataSourceType::try_from(*s).ok()).collect()
    };
    vec![
        LaneInfo {
            name: "fast",
            interval: Duration::from_micros(info.fast_lane_interval),
            sources: conv(&info.fast_lane_sources),
        },
        LaneInfo {
            name: "pace",
            interval: Duration::from_micros(info.pace_lane_interval),
            sources: conv(&info.pace_lane_sources),
        },
        LaneInfo {
            name: "slow",
            interval: Duration::from_micros(info.slow_lane_interval),
            sources: conv(&info.slow_lane_sources),
        },
    ]
}

/// The data sources to request in `StartCollecting`: every source the
/// device announces in the three `SessionInfo` lanes, once each, in lane
/// order.
///
/// The raw values are kept, also the ones this build doesn't know (newer
/// TaskMonitor): the device sends them and [`Sample::from_data`] skips them.
///
/// # Arguments
/// * `info` - The device's `SessionInfo`.
///
/// # Returns
/// The `DataSourceType` values; empty if the device announced none.
pub fn requested_sources(info: &monitor::SessionInfo) -> Vec<i32> {
    let mut sources = Vec::new();
    for s in info.fast_lane_sources.iter().chain(&info.pace_lane_sources).chain(&info.slow_lane_sources) {
        if !sources.contains(s) {
            sources.push(*s);
        }
    }
    sources
}

/// Runs one connection from TCP connect until it ends.
///
/// Sends the Descriptor and `CreateSession`, waits for `SetSession`, sends
/// `GetStartupData` and `StartCollecting`, then loops: read and decode the
/// frames the device streams, forward samples, send keep-alives, and give up
/// after a silence longer than the longest lane interval plus
/// [`SILENCE_MARGIN`]. When stopped, `StopCollecting` is sent before the
/// socket closes.
///
/// # Arguments
/// * `cfg` - Device settings.
/// * `rx` - Commands from the [`ClientHandle`].
/// * `sink` - Receives every event.
///
/// # Returns
/// Why the connection ended.
fn connection<F: Fn(ClientEvent)>(cfg: &ClientConfig, rx: &Receiver<Command>, sink: &F) -> Exit {
    let (stream, peer) = match open(&cfg.target) {
        Ok(s) => s,
        Err(e) => return Exit::Lost(e),
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(POLL_TICK));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut conn = Conn {
        stream,
        last_tx: Instant::now(),
    };

    // 1. Descriptor, then 2. CreateSession.
    let descriptor = collector::Message {
        r#type: collector::message::Type::Descriptor as i32,
        data: Some(pack(&collector::Descriptor {
            id: cfg.descriptor_id.clone(),
        })),
    };
    if let Err(e) = conn.send_env(&to_monitor(&descriptor)) {
        return Exit::Lost(e);
    }
    sink(ClientEvent::Connected { peer });
    if let Err(e) = conn.request(Req::CreateSession) {
        return Exit::Lost(e);
    }

    let connected_at = Instant::now();
    let mut last_rx = Instant::now();
    let mut decoder = FrameDecoder::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut session: Option<monitor::SessionInfo> = None;
    let mut silence_limit = SESSION_REPLY_TIMEOUT;

    loop {
        match rx.try_recv() {
            Ok(Command::Stop) | Err(TryRecvError::Disconnected) => {
                if session.is_some() {
                    // Best effort: the device also stops when the socket closes.
                    let _ = conn.request(Req::StopCollecting);
                }
                return Exit::Stopped;
            }
            Err(TryRecvError::Empty) => {}
        }

        match conn.stream.read(&mut buf) {
            Ok(0) => return Exit::Lost("device closed the connection".into()),
            Ok(n) => {
                decoder.push(&buf[..n]);
                last_rx = Instant::now();
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Exit::Lost(format!("read failed: {e}")),
        }

        loop {
            let env = match decoder.next_envelope() {
                Ok(Some(env)) => env,
                Ok(None) => break,
                Err(e) => return Exit::Lost(format!("bad frame: {e}")),
            };
            if env.origin != Recipient::Monitor as i32 {
                continue;
            }
            let Some(any) = env.mesg.as_ref() else { continue };
            let msg: monitor::Message = match unpack(any) {
                Ok(m) => m,
                Err(e) => {
                    log::warn!("dropping envelope: {e}");
                    continue;
                }
            };
            let Some(payload) = msg.payload.as_ref() else { continue };
            match monitor::message::Type::try_from(msg.r#type) {
                Ok(monitor::message::Type::SetSession) => {
                    let info: monitor::SessionInfo = match unpack(payload) {
                        Ok(i) => i,
                        Err(e) => return Exit::Lost(format!("bad SessionInfo: {e}")),
                    };
                    if session.is_some() {
                        log::warn!("ignoring second SetSession on the same connection");
                        continue;
                    }
                    let sources = requested_sources(&info);
                    if sources.is_empty() {
                        return Exit::Lost("device announced no data sources".into());
                    }
                    let lane_info = lanes_of(&info);
                    let longest = lane_info
                        .iter()
                        .filter(|l| !l.sources.is_empty())
                        .map(|l| l.interval)
                        .max()
                        .unwrap_or_default();
                    silence_limit = longest + SILENCE_MARGIN;
                    sink(ClientEvent::SessionStarted {
                        info: info.clone(),
                        lanes: lane_info,
                        target: cfg.target.clone(),
                        started: now_secs(),
                    });
                    session = Some(info);
                    // From here on the device streams the requested data; nothing is polled.
                    if let Err(e) = conn.request(Req::GetStartupData).and_then(|()| conn.start_collecting(&sources)) {
                        return Exit::Lost(e);
                    }
                }
                Ok(monitor::message::Type::Data) => {
                    let data: monitor::Data = match unpack(payload) {
                        Ok(d) => d,
                        Err(e) => {
                            log::warn!("bad Data: {e}");
                            continue;
                        }
                    };
                    match Sample::from_data(&data, now_secs()) {
                        Ok(Some(s)) => sink(ClientEvent::Sample(Arc::new(s))),
                        Ok(None) => {}
                        Err(e) => log::warn!("bad Data payload: {e}"),
                    }
                }
                Ok(monitor::message::Type::Status) => {
                    if let Ok(s) = unpack::<monitor::Status>(payload) {
                        sink(ClientEvent::Status(s));
                    }
                }
                _ => log::debug!("unknown monitor message type {}", msg.r#type),
            }
        }

        let now = Instant::now();
        match &session {
            None => {
                if now.duration_since(connected_at) > SESSION_REPLY_TIMEOUT {
                    return Exit::Lost("device did not answer CreateSession".into());
                }
            }
            Some(info) => {
                let keep_alive = Duration::from_micros(info.keep_alive_interval);
                if !keep_alive.is_zero() && now.duration_since(conn.last_tx) >= keep_alive / 2
                    && let Err(e) = conn.request(Req::KeepAlive) {
                        return Exit::Lost(e);
                    }
                if now.duration_since(last_rx) > silence_limit {
                    return Exit::Lost(format!(
                        "no data from device for {} s",
                        silence_limit.as_secs()
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_keep_known_sources() {
        let info = monitor::SessionInfo {
            fast_lane_interval: 1_000_000,
            fast_lane_sources: vec![DataSourceType::SysProcStatSource as i32, DataSourceType::LogPackageSource as i32, 99],
            slow_lane_interval: 5_000_000,
            ..Default::default()
        };
        let lanes = lanes_of(&info);
        assert_eq!(lanes.len(), 3);
        assert_eq!(lanes[0].interval, Duration::from_secs(1));
        assert_eq!(lanes[0].sources, vec![DataSourceType::SysProcStatSource, DataSourceType::LogPackageSource]);
        assert!(lanes[1].interval.is_zero() && lanes[2].sources.is_empty());
    }

    #[test]
    fn requests_all_lane_sources_once() {
        let info = monitor::SessionInfo {
            fast_lane_sources: vec![DataSourceType::SysProcStatSource as i32, DataSourceType::LogPackageSource as i32],
            pace_lane_sources: vec![DataSourceType::ProcInfoSource as i32, DataSourceType::SysProcStatSource as i32],
            slow_lane_sources: vec![DataSourceType::ProcAcctSource as i32, 99],
            ..Default::default()
        };
        assert_eq!(
            requested_sources(&info),
            vec![
                DataSourceType::SysProcStatSource as i32,
                DataSourceType::LogPackageSource as i32,
                DataSourceType::ProcInfoSource as i32,
                DataSourceType::ProcAcctSource as i32,
                99,
            ]
        );
        assert!(requested_sources(&monitor::SessionInfo::default()).is_empty());
    }
}
