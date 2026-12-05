//! TCP live-session client.
//!
//! Runs on its own thread and drives the TaskMonitor request/response flow:
//! connect, send the Descriptor, request a session, then poll each data source
//! on the lane timers the device announced in `SessionInfo`. Intervals,
//! sources and keep-alive all come from the device (taskmonitor.conf); nothing
//! is hard-coded here except connection timeouts and the reconnect delay.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::proto::{
    Recipient, collector,
    collector::request::Type as Req,
    monitor::{self, session_info::DataSource},
};
use crate::sample::{Sample, now_secs};
use crate::wire::{FrameDecoder, encode_frame, pack, to_monitor, unpack};

pub const DEFAULT_PORT: u16 = 3357;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const SESSION_REPLY_TIMEOUT: Duration = Duration::from_secs(3);
const RECONNECT_DELAY: Duration = Duration::from_secs(3);
const POLL_TICK: Duration = Duration::from_millis(50);
/// Extra silence tolerated beyond the longest lane interval before resetting.
const SILENCE_MARGIN: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceTarget {
    pub name: String,
    pub address: String,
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

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub target: DeviceTarget,
    pub auto_reconnect: bool,
    /// Descriptor id sent to the device; it seeds the session hash.
    pub descriptor_id: String,
}

/// One polling lane as announced by the device.
#[derive(Debug, Clone)]
pub struct LaneInfo {
    pub name: &'static str,
    pub interval: Duration,
    pub sources: Vec<DataSource>,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ClientEvent {
    Connecting { attempt: u32, target: DeviceTarget },
    Connected { peer: SocketAddr },
    SessionStarted {
        info: monitor::SessionInfo,
        lanes: Vec<LaneInfo>,
        target: DeviceTarget,
        started: u64,
    },
    Sample(Arc<Sample>),
    Status(monitor::Status),
    Disconnected { reason: String },
    Finished,
}

enum Command {
    Stop,
}

pub struct ClientHandle {
    cmd: Sender<Command>,
    join: Option<JoinHandle<()>>,
}

impl ClientHandle {
    /// Ask the client to disconnect; does not block.
    pub fn stop(&self) {
        let _ = self.cmd.send(Command::Stop);
    }

    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(|j| j.is_finished())
    }
}

impl Drop for ClientHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start a client thread. `sink` receives every event on that thread.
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

enum Exit {
    Stopped,
    Lost(String),
}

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

struct Conn {
    stream: TcpStream,
    last_tx: Instant,
}

impl Conn {
    fn send_env(&mut self, env: &crate::proto::Envelope) -> Result<(), String> {
        let frame = encode_frame(env).map_err(|e| e.to_string())?;
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("send failed: {e}"))?;
        self.last_tx = Instant::now();
        Ok(())
    }

    fn request(&mut self, t: Req) -> Result<(), String> {
        let id = t.as_str_name().to_string();
        self.send_env(&to_monitor(&collector::Request {
            id,
            r#type: t as i32,
            data: None,
        }))
    }
}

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

struct Lane {
    interval: Duration,
    requests: Vec<Req>,
    next: Instant,
}

pub fn request_for(src: DataSource) -> Req {
    match src {
        DataSource::ProcInfo => Req::GetProcInfo,
        DataSource::ProcAcct => Req::GetProcAcct,
        DataSource::ProcEvent => Req::GetProcEventStats,
        DataSource::ContextInfo => Req::GetContextInfo,
        DataSource::SysProcStat => Req::GetSysProcStat,
        DataSource::SysProcMemInfo => Req::GetSysProcMemInfo,
        DataSource::SysProcPressure => Req::GetSysProcPressure,
        DataSource::SysProcDiskStats => Req::GetSysProcDiskStats,
        DataSource::SysProcBuddyInfo => Req::GetSysProcBuddyInfo,
        DataSource::SysProcWireless => Req::GetSysProcWireless,
        DataSource::SysProcVmStat => Req::GetSysProcVmStat,
    }
}

pub fn lanes_of(info: &monitor::SessionInfo) -> Vec<LaneInfo> {
    let conv = |v: &[i32]| -> Vec<DataSource> {
        v.iter().filter_map(|s| DataSource::try_from(*s).ok()).collect()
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
    let mut lanes: Vec<Lane> = Vec::new();
    let mut session: Option<monitor::SessionInfo> = None;
    let mut silence_limit = SESSION_REPLY_TIMEOUT;

    loop {
        match rx.try_recv() {
            Ok(Command::Stop) | Err(TryRecvError::Disconnected) => return Exit::Stopped,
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
                    let lane_info = lanes_of(&info);
                    let now = Instant::now();
                    lanes = lane_info
                        .iter()
                        .filter(|l| !l.interval.is_zero() && !l.sources.is_empty())
                        .map(|l| Lane {
                            interval: l.interval,
                            requests: l.sources.iter().map(|s| request_for(*s)).collect(),
                            next: now, // poll everything right away
                        })
                        .collect();
                    let longest = lanes.iter().map(|l| l.interval).max().unwrap_or_default();
                    silence_limit = longest + SILENCE_MARGIN;
                    sink(ClientEvent::SessionStarted {
                        info: info.clone(),
                        lanes: lane_info,
                        target: cfg.target.clone(),
                        started: now_secs(),
                    });
                    session = Some(info);
                    if let Err(e) = conn.request(Req::GetStartupData) {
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
                for lane in &mut lanes {
                    if now >= lane.next {
                        for r in lane.requests.clone() {
                            if let Err(e) = conn.request(r) {
                                return Exit::Lost(e);
                            }
                        }
                        lane.next += lane.interval;
                        if lane.next <= now {
                            lane.next = now + lane.interval;
                        }
                    }
                }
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
    fn every_source_maps_to_a_request() {
        for s in 0..=10 {
            let src = DataSource::try_from(s).unwrap();
            assert_ne!(request_for(src), Req::Uninitialized);
        }
    }
}
