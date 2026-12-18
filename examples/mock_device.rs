// SPDX-License-Identifier: GPL-3.0-or-later

//! A fake TaskMonitor device for trying TkmViewer without hardware.
//!
//! ```text
//! cargo run --example mock_device -- [--port 3357] [--fast-ms 1000] [--pace-ms 2000] [--slow-ms 5000]
//! ```
//!
//! Speaks the same TCP protocol as TaskMonitor's TCPServer/TCPCollector:
//! reads the Descriptor, answers CreateSession with a SessionInfo carrying the
//! lane intervals given on the command line and, once the client sends
//! StartCollecting with the DataSources it wants (LibTaskMonitor v1.5.0),
//! streams synthetic Data of these sources for each lane on its timer
//! (LibTaskMonitor v1.4.0), log packages included. Drops a client that stays
//! silent past the keep-alive.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tkmviewer::hash::jnk_hsh;
use tkmviewer::proto::{
    Envelope, Recipient, collector,
    collector::request::Type as Req,
    monitor,
    types::{self, DataSourceType, log_entry::Priority},
};
use tkmviewer::wire::{FrameDecoder, encode_frame, pack, to_collector, unpack};

/// xorshift64 pseudo-random generator; good enough for synthetic data and
/// free of dependencies.
///
/// # See also
///
/// Marsaglia, "Xorshift RNGs", Journal of Statistical Software 8(14), 2003:
/// <https://doi.org/10.18637/jss.v008.i14>
struct Rng(u64);
impl Rng {
    /// Next 64-bit value (shifts 13, 7, 17). The state must not be zero.
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// Uniform value in `[0, 1)` with a 1/10000 step.
    fn f(&mut self) -> f64 {
        (self.next() % 10_000) as f64 / 10_000.0
    }
    /// Value in `lo..=hi`.
    ///
    /// # Panics
    ///
    /// When `hi < lo`.
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }
}

/// One simulated process.
struct Proc {
    /// Process id.
    pid: u32,
    /// Parent process id (0 for pid 1).
    ppid: u32,
    /// Command name.
    comm: String,
    /// Index into [`CONTEXTS`].
    ctx: usize,
    /// Current CPU percent; random walk.
    cpu: f64,
    /// Cumulative CPU time.
    cpu_time: u64,
    /// Resident set size in KiB.
    rss: u64,
    /// Open file descriptors.
    fds: u32,
    /// Cumulative bytes read.
    io_r: u64,
    /// Cumulative bytes written.
    io_w: u64,
}

/// State of the simulated device, advanced once a second by [`Sim::step`].
struct Sim {
    /// Random source.
    rng: Rng,
    /// Pretend boot time (about 4 h ago), for the monotonic clock.
    boot: Instant,
    /// CPU cores reported.
    cores: usize,
    /// Running processes (30 to 70).
    procs: Vec<Proc>,
    /// Next pid to hand out.
    next_pid: u32,
    /// Per disk: cumulative (reads, writes, ms spent doing I/O).
    disk: [(u64, u64, u64); 2],
    /// Cumulative vmstat counters.
    vm: [u64; 32],
    /// Cumulative PSI `total` (µs) for cpu/memory/io, some and full.
    psi_total: [u64; 6],
    /// MemAvailable in KiB; random walk.
    mem_avail: f64,
}

/// Simulated contexts: (name, context id).
const CONTEXTS: [(&str, u64); 3] = [("root", 0x1a2b3c4d5e6f7081), ("container-app", 0x9abcdef012345678), ("container-db", 0x0fedcba987654321)];
/// Log message templates; `{n}` becomes a random number.
const LOG_MESSAGES: [&str; 8] = [
    "request {n} served",
    "connection from 10.0.0.{n} accepted",
    "cache miss for key {n}",
    "retrying operation {n}",
    "disk usage at {n} blocks",
    "worker {n} restarted",
    "timeout waiting for peer {n}",
    "configuration reloaded",
];
/// Process names; later copies get a `-N` suffix.
const NAMES: [&str; 14] = [
    "systemd", "journald", "dbus-daemon", "NetworkManager", "sshd", "taskmonitor", "app-server", "worker", "postgres", "redis",
    "nginx", "cron", "udevd", "logrotate",
];

impl Sim {
    /// A device with `cores` CPUs and 48 processes.
    fn new(cores: usize) -> Self {
        let mut s = Sim {
            rng: Rng(0x2545F4914F6CDD1D ^ now()),
            boot: Instant::now() - Duration::from_secs(4 * 3600 + 1234),
            cores,
            procs: Vec::new(),
            next_pid: 1,
            disk: [(0, 0, 0); 2],
            vm: [0; 32],
            psi_total: [0; 6],
            mem_avail: 1_400_000.0,
        };
        for i in 0..48 {
            s.spawn(i);
        }
        s
    }

    /// Adds a process named after `NAMES[i % 14]` with a random parent; the
    /// name decides its context (databases, app tier or root).
    fn spawn(&mut self, i: usize) {
        let pid = self.next_pid;
        self.next_pid += self.rng.range(1, 7) as u32;
        let ppid = if pid == 1 { 0 } else { self.procs.get(self.rng.next() as usize % self.procs.len().max(1)).map(|p| p.pid).unwrap_or(1) };
        let name = NAMES[i % NAMES.len()];
        let ctx = if name.starts_with("postgres") || name == "redis" { 2 } else if name.starts_with("app") || name == "worker" || name == "nginx" { 1 } else { 0 };
        self.procs.push(Proc {
            pid,
            ppid,
            comm: if i >= NAMES.len() { format!("{name}-{}", i / NAMES.len()) } else { name.to_string() },
            ctx,
            cpu: self.rng.f() * 5.0,
            cpu_time: self.rng.range(10, 100_000),
            rss: self.rng.range(800, 120_000),
            fds: self.rng.range(3, 200) as u32,
            io_r: 0,
            io_w: 0,
        });
    }

    /// Monotonic clock in seconds since the pretend boot.
    fn mono(&self) -> u64 {
        self.boot.elapsed().as_secs()
    }

    /// Advances the simulation by one tick: CPU, memory and I/O random
    /// walks, occasional process exit and spawn, and growing counters.
    fn step(&mut self) {
        let n = self.procs.len();
        for k in 0..n {
            let r1 = self.rng.f();
            let r2 = self.rng.f();
            let p = &mut self.procs[k];
            p.cpu = (p.cpu + (r1 - 0.5) * 8.0).clamp(0.0, if p.comm.starts_with("worker") { 95.0 } else { 40.0 });
            p.cpu_time += p.cpu as u64;
            p.rss = ((p.rss as f64) * (1.0 + (r2 - 0.5) * 0.02)) as u64;
            p.io_r += (r1 * 40_000.0) as u64;
            p.io_w += (r2 * 20_000.0) as u64;
        }
        // Process churn: about one exit and one new process a second, so
        // each ProcInfo list differs from the one before.
        if self.rng.f() < 0.5 && self.procs.len() > 35 {
            let k = 10 + self.rng.next() as usize % (self.procs.len() - 10);
            self.procs.remove(k);
        }
        if self.rng.f() < 0.5 && self.procs.len() < 65 {
            let i = self.rng.next() as usize % NAMES.len() + NAMES.len();
            self.spawn(i);
        }
        for d in &mut self.disk {
            d.0 += self.rng.range(0, 120);
            d.1 += self.rng.range(0, 80);
            d.2 += self.rng.range(0, 700);
        }
        for v in &mut self.vm {
            *v += self.rng.range(0, 50);
        }
        for t in &mut self.psi_total {
            *t += self.rng.range(0, 20_000);
        }
        self.mem_avail = (self.mem_avail + (self.rng.f() - 0.5) * 40_000.0).clamp(300_000.0, 1_800_000.0);
    }

    /// Synthetic data for one source on a lane update.
    ///
    /// # Returns
    ///
    /// Zero or more `(DataSourceType, packed payload)` pairs, each sent as one
    /// `monitor::Data` message. A log package is only sent when there are
    /// entries, as TaskMonitor does.
    fn payload(&mut self, src: DataSourceType) -> Vec<(DataSourceType, prost_types::Any)> {
        match src {
            DataSourceType::LogPackageSource => {
                let n = self.rng.range(0, 4) as usize;
                if n == 0 {
                    return Vec::new();
                }
                let entry = (0..n)
                    .map(|_| {
                        // Each entry has its own time, to the microsecond.
                        let sys = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
                        let mono = self.boot.elapsed();
                        let p = &self.procs[self.rng.next() as usize % self.procs.len()];
                        let (pid, comm, ctx) = (p.pid, p.comm.clone(), CONTEXTS[p.ctx].1);
                        let prio = match self.rng.range(0, 99) {
                            0 => Priority::Fatal,
                            1..=4 => Priority::Error,
                            5..=14 => Priority::Warn,
                            15..=29 => Priority::Notice,
                            30..=74 => Priority::Info,
                            75..=94 => Priority::Debug,
                            _ => Priority::Verbose,
                        };
                        let message = LOG_MESSAGES[self.rng.next() as usize % LOG_MESSAGES.len()].replace("{n}", &self.rng.range(1, 9999).to_string());
                        types::LogEntry {
                            app_name: comm,
                            pid,
                            // Root context: same pid; containers: their own numbering.
                            cpid: if ctx == CONTEXTS[0].1 { pid } else { pid % 97 + 1 },
                            cid: ctx,
                            prio: prio as i32,
                            message,
                            system_time_sec: sys.as_secs(),
                            system_time_usec: sys.subsec_micros(),
                            monotonic_time_sec: mono.as_secs(),
                            monotonic_time_usec: mono.subsec_micros(),
                        }
                    })
                    .collect();
                vec![(DataSourceType::LogPackageSource, pack(&types::LogPackage { entry }))]
            }
            DataSourceType::SysProcStatSource => {
                let mut core = Vec::new();
                let mut tot = (0u32, 0u32, 0u32);
                for c in 0..self.cores {
                    let usr = self.rng.range(2, 60) as u32;
                    let sys = self.rng.range(1, 20) as u32;
                    let iow = self.rng.range(0, 6) as u32;
                    tot = (tot.0 + usr, tot.1 + sys, tot.2 + iow);
                    core.push(types::CpuStat { name: format!("cpu{c}"), all: usr + sys + iow, usr, sys, iow });
                }
                let n = self.cores as u32;
                let cpu = types::CpuStat {
                    name: "cpu".into(),
                    all: (tot.0 + tot.1 + tot.2) / n,
                    usr: tot.0 / n,
                    sys: tot.1 / n,
                    iow: tot.2 / n,
                };
                vec![(DataSourceType::SysProcStatSource, pack(&types::SysProcStat { cpu: Some(cpu), core }))]
            }
            DataSourceType::SysProcMemInfoSource => {
                let total = 2_048_000u64;
                let avail = self.mem_avail as u64;
                vec![(
                    DataSourceType::SysProcMemInfoSource,
                    pack(&types::SysProcMemInfo {
                        mem_total: total,
                        mem_free: avail / 3,
                        mem_available: avail,
                        mem_cached: avail / 2,
                        mem_percent: (avail * 100 / total) as u32,
                        active: (total - avail) / 2,
                        inactive: avail / 4,
                        slab: 60_000,
                        kreclaimable: 30_000,
                        sreclaimable: 28_000,
                        sunreclaim: 32_000,
                        kernel_stack: 6_000,
                        swap_total: 512_000,
                        swap_free: 480_000 - self.rng.range(0, 20_000),
                        swap_cached: 1_000,
                        swap_percent: 93,
                        cma_total: 65_536,
                        cma_free: 40_000,
                    }),
                )]
            }
            DataSourceType::SysProcPressureSource => {
                let psi = |k: usize, scale: f64, r: &mut Rng| {
                    Some(types::PsiData {
                        avg10: (r.f() * scale) as f32,
                        avg60: (r.f() * scale * 0.7) as f32,
                        avg300: (r.f() * scale * 0.4) as f32,
                        total: self.psi_total[k],
                    })
                };
                let rng = &mut self.rng;
                let p = types::SysProcPressure {
                    cpu_some: psi(0, 25.0, rng),
                    cpu_full: psi(1, 0.0, rng),
                    mem_some: psi(2, 6.0, rng),
                    mem_full: psi(3, 2.0, rng),
                    io_some: psi(4, 12.0, rng),
                    io_full: psi(5, 5.0, rng),
                };
                vec![(DataSourceType::SysProcPressureSource, pack(&p))]
            }
            DataSourceType::ProcInfoSource => {
                let entry = self
                    .procs
                    .iter()
                    .map(|p| types::ProcInfoEntry {
                        comm: p.comm.clone(),
                        pid: p.pid,
                        ppid: p.ppid,
                        nstgid: if p.ctx == 0 { p.pid } else { p.pid % 97 + 1 },
                        ctx_id: CONTEXTS[p.ctx].1,
                        ctx_name: CONTEXTS[p.ctx].0.into(),
                        cpu_time: p.cpu_time,
                        cpu_percent: p.cpu as u32,
                        mem_rss: p.rss,
                        mem_pss: p.rss * 7 / 10,
                        fd_count: p.fds,
                    })
                    .collect();
                vec![(DataSourceType::ProcInfoSource, pack(&types::ProcInfo { entry }))]
            }
            DataSourceType::ContextInfoSource => {
                let entry = CONTEXTS
                    .iter()
                    .enumerate()
                    .map(|(i, (name, id))| {
                        let ps = self.procs.iter().filter(|p| p.ctx == i);
                        let (cpu, time, rss, fds) = ps.fold((0.0, 0, 0, 0), |a, p| (a.0 + p.cpu, a.1 + p.cpu_time, a.2 + p.rss, a.3 + p.fds));
                        types::ContextInfoEntry {
                            ctx_id: *id,
                            ctx_name: name.to_string(),
                            total_cpu_time: time,
                            total_cpu_percent: cpu as u32,
                            total_mem_rss: rss,
                            total_mem_pss: rss * 7 / 10,
                            total_fd_count: fds,
                        }
                    })
                    .collect();
                vec![(DataSourceType::ContextInfoSource, pack(&types::ContextInfo { entry }))]
            }
            DataSourceType::ProcEventSource => vec![(
                DataSourceType::ProcEventSource,
                pack(&types::ProcEvent {
                    fork_count: self.rng.range(0, 30) as u32,
                    exec_count: self.rng.range(0, 20) as u32,
                    exit_count: self.rng.range(0, 25) as u32,
                    uid_count: self.rng.range(0, 2) as u32,
                    gid_count: self.rng.range(0, 1) as u32,
                }),
            )],
            DataSourceType::SysProcDiskStatsSource => {
                let disk = [("mmcblk0", 179, 0), ("sda", 8, 0)]
                    .iter()
                    .zip(self.disk.iter())
                    .map(|((name, maj, min), d)| types::DiskStatEntry {
                        node_major: *maj,
                        node_minor: *min,
                        name: name.to_string(),
                        reads_completed: d.0,
                        reads_merged: d.0 / 10,
                        reads_spent_ms: d.0 * 2,
                        writes_completed: d.1,
                        writes_merged: d.1 / 8,
                        writes_spent_ms: d.1 * 3,
                        io_in_progress: self.rng.range(0, 4),
                        io_spent_ms: d.2,
                        io_weighted_ms: d.2 * 2,
                    })
                    .collect();
                vec![(DataSourceType::SysProcDiskStatsSource, pack(&types::SysProcDiskStats { disk }))]
            }
            DataSourceType::SysProcBuddyInfoSource => vec![(
                DataSourceType::SysProcBuddyInfoSource,
                pack(&types::SysProcBuddyInfo {
                    node: vec![
                        types::BuddyInfo { name: "Node 0".into(), zone: "DMA".into(), data: "12 8 5 3 2 1 1 0 1 1 2".into() },
                        types::BuddyInfo {
                            name: "Node 0".into(),
                            zone: "Normal".into(),
                            data: format!("{} 420 210 90 40 12 6 3 1 0 0", self.rng.range(800, 1200)),
                        },
                    ],
                }),
            )],
            DataSourceType::SysProcWirelessSource => vec![(
                DataSourceType::SysProcWirelessSource,
                pack(&types::SysProcWireless {
                    ifw: vec![types::WlanInterface {
                        name: "wlan0".into(),
                        status: "0000".into(),
                        quality_link: self.rng.range(45, 70) as i32,
                        quality_level: -(self.rng.range(40, 65) as i32),
                        quality_noise: -256,
                        missed_beacon: self.rng.range(0, 3) as u32,
                        ..Default::default()
                    }],
                }),
            )],
            DataSourceType::SysProcVmStatSource => {
                let v = self.vm;
                vec![(
                    DataSourceType::SysProcVmStatSource,
                    pack(&types::SysProcVmStat {
                        pgpgin: v[0] * 40,
                        pgpgout: v[1] * 30,
                        pswpin: v[2] / 10,
                        pswpout: v[3] / 10,
                        pgmajfault: v[4],
                        pgreuse: v[5],
                        pgsteal_kswapd: v[6],
                        pgscan_kswapd: v[11],
                        oom_kill: 0,
                        thp_fault_alloc: v[21],
                        ..Default::default()
                    }),
                )]
            }
            DataSourceType::ProcAcctSource => self
                .procs
                .iter()
                .map(|p| {
                    (
                        DataSourceType::ProcAcctSource,
                        pack(&types::ProcAcct {
                            ac_comm: p.comm.clone(),
                            ac_uid: if p.ctx == 0 { 0 } else { 1000 },
                            ac_gid: if p.ctx == 0 { 0 } else { 1000 },
                            ac_pid: p.pid,
                            ac_ppid: p.ppid,
                            ac_utime: p.cpu_time * 7_000,
                            ac_stime: p.cpu_time * 3_000,
                            cpu: Some(types::ProcAcctCpu { cpu_count: p.cpu_time, cpu_delay_total: p.cpu_time * 1_200, cpu_delay_average: 1_200, ..Default::default() }),
                            mem: Some(types::ProcAcctMem { coremem: p.rss, virtmem: p.rss * 4, hiwater_rss: p.rss * 11 / 10, hiwater_vm: p.rss * 5 }),
                            ctx: Some(types::ProcAcctCtx { nvcsw: p.cpu_time * 3, nivcsw: p.cpu_time / 2 }),
                            io: Some(types::ProcAcctIo {
                                read_bytes: p.io_r * 4096,
                                write_bytes: p.io_w * 4096,
                                read_char: p.io_r * 5000,
                                write_char: p.io_w * 5000,
                                read_syscalls: p.io_r,
                                write_syscalls: p.io_w,
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                    )
                })
                .collect(),
        }
    }
}

/// Host time, seconds since the Unix epoch.
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// Writes one framed envelope ([`encode_frame`]).
///
/// # Errors
///
/// Socket write errors.
fn send(s: &mut TcpStream, env: &Envelope) -> std::io::Result<()> {
    s.write_all(&encode_frame(env).expect("frame"))
}

/// Wraps a payload in a `monitor::Message` envelope addressed to the
/// collector (the viewer).
fn monitor_msg(t: monitor::message::Type, payload: prost_types::Any) -> Envelope {
    to_collector(&monitor::Message { r#type: t as i32, payload: Some(payload) })
}

/// Serves one client until it disconnects or goes silent.
///
/// Expects a `Descriptor` first, answers `CreateSession` with a
/// `SessionInfo`, ignores `GetStartupData` and `KeepAlive`, and between
/// `StartCollecting` and `StopCollecting` sends [`Sim::payload`] for every
/// requested source of each lane when its interval elapses. As TaskMonitor,
/// it closes the connection when `StartCollecting` carries no
/// `DataSources` or no valid source, ignores the sources it doesn't
/// announce, and lets a new `StartCollecting` replace the requested sources.
///
/// # Arguments
///
/// * `s` - accepted connection.
/// * `lanes` - fast, pace and slow lane intervals in microseconds.
/// * `keep_alive_us` - silence after which the client is dropped.
///
/// # Errors
///
/// Socket errors and undecodable frames.
fn serve(mut s: TcpStream, lanes: [u64; 3], keep_alive_us: u64) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_millis(100)))?;
    let mut dec = FrameDecoder::new();
    let mut buf = vec![0u8; 16 * 1024];
    let mut have_descriptor = false;
    let mut descriptor_id = String::new();
    let mut sim = Sim::new(4);
    let mut last_rx = Instant::now();
    let mut last_step = Instant::now();
    let sources = lane_sources();
    // Next update per lane while collecting.
    let mut collecting: Option<[Instant; 3]> = None;
    // Sources the client asked for in StartCollecting.
    let mut requested: Vec<DataSourceType> = Vec::new();
    loop {
        match s.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => dec.push(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e),
        }
        if last_rx.elapsed() > Duration::from_micros(keep_alive_us) {
            println!("client inactive, dropping");
            return Ok(());
        }
        if last_step.elapsed() >= Duration::from_secs(1) {
            sim.step();
            last_step = Instant::now();
        }
        if let Some(next) = &mut collecting {
            let now_i = Instant::now();
            for (k, due) in next.iter_mut().enumerate() {
                if lanes[k] == 0 || now_i < *due {
                    continue;
                }
                *due = now_i + Duration::from_micros(lanes[k]);
                let (sys, mono) = (now(), sim.mono());
                for src in sources[k].iter().filter(|s| requested.contains(s)) {
                    for (what, payload) in sim.payload(*src) {
                        let data = monitor::Data {
                            what: what as i32,
                            system_time_sec: sys,
                            monotonic_time_sec: mono,
                            receive_time_sec: 0,
                            payload: Some(payload),
                        };
                        send(&mut s, &monitor_msg(monitor::message::Type::Data, pack(&data)))?;
                    }
                }
            }
        }
        while let Some(env) = dec.next_envelope().map_err(|e| std::io::Error::other(e.to_string()))? {
            if env.origin != Recipient::Collector as i32 {
                println!("bad origin, closing");
                return Ok(());
            }
            let any = env.mesg.unwrap_or_default();
            if !have_descriptor {
                let m: collector::Message = unpack(&any).map_err(|e| std::io::Error::other(e.to_string()))?;
                let d: collector::Descriptor = unpack(m.data.as_ref().unwrap()).map_err(|e| std::io::Error::other(e.to_string()))?;
                descriptor_id = d.id;
                have_descriptor = true;
                println!("descriptor from {descriptor_id}");
                continue;
            }
            let Ok(req) = unpack::<collector::Request>(&any) else { continue };
            last_rx = Instant::now();
            let t = Req::try_from(req.r#type).unwrap_or(Req::Uninitialized);
            match t {
                Req::CreateSession => {
                    let hash = jnk_hsh(&format!("{descriptor_id}{:X}", sim.rng.next() as u32)).to_string();
                    println!("session {hash}");
                    let info = monitor::SessionInfo {
                        hash,
                        name: String::new(),
                        fast_lane_interval: lanes[0],
                        pace_lane_interval: lanes[1],
                        slow_lane_interval: lanes[2],
                        fast_lane_sources: sources[0].iter().map(|d| *d as i32).collect(),
                        pace_lane_sources: sources[1].iter().map(|d| *d as i32).collect(),
                        slow_lane_sources: sources[2].iter().map(|d| *d as i32).collect(),
                        core_count: sim.cores as u32,
                        keep_alive_interval: keep_alive_us,
                        libtkm_version: tkmviewer::proto::SCHEMA_VERSION.into(),
                    };
                    send(&mut s, &monitor_msg(monitor::message::Type::SetSession, pack(&info)))?;
                }
                Req::StartCollecting => {
                    let Some(wanted) = req.data.as_ref().and_then(|d| unpack::<collector::DataSources>(d).ok()) else {
                        println!("StartCollecting without DataSources, closing");
                        return Ok(());
                    };
                    let valid: Vec<DataSourceType> = wanted.sources.iter().filter_map(|v| DataSourceType::try_from(*v).ok()).collect();
                    if valid.is_empty() {
                        println!("StartCollecting with no valid source, closing");
                        return Ok(());
                    }
                    requested.clear();
                    for t in valid {
                        if !sources.iter().any(|l| l.contains(&t)) {
                            println!("source {} not available, ignored", t.as_str_name());
                        } else if !requested.contains(&t) {
                            requested.push(t);
                        }
                    }
                    println!("start collecting {:?}", requested.iter().map(|t| t.as_str_name()).collect::<Vec<_>>());
                    let now_i = Instant::now();
                    collecting.get_or_insert([now_i; 3]);
                }
                Req::StopCollecting => {
                    println!("stop collecting");
                    collecting = None;
                }
                Req::GetStartupData | Req::KeepAlive | Req::Uninitialized => {}
            }
        }
    }
}

/// Data sources of the fast, pace and slow lanes.
fn lane_sources() -> [Vec<DataSourceType>; 3] {
    [
        vec![DataSourceType::SysProcStatSource, DataSourceType::SysProcMemInfoSource, DataSourceType::LogPackageSource],
        vec![
            DataSourceType::ProcInfoSource,
            DataSourceType::ContextInfoSource,
            DataSourceType::ProcEventSource,
            DataSourceType::SysProcPressureSource,
            DataSourceType::SysProcDiskStatsSource,
        ],
        vec![DataSourceType::ProcAcctSource, DataSourceType::SysProcBuddyInfoSource, DataSourceType::SysProcWirelessSource, DataSourceType::SysProcVmStatSource],
    ]
}

/// Parses the options, listens on `0.0.0.0:PORT` and serves each client on
/// its own thread. Exits with status 2 on a bad option.
fn main() {
    let mut port = 3357u16;
    let mut ms = [1000u64, 2000, 5000];
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let v = args.next().and_then(|v| v.parse::<u64>().ok());
        match (a.as_str(), v) {
            ("--port", Some(v)) => port = v as u16,
            ("--fast-ms", Some(v)) => ms[0] = v,
            ("--pace-ms", Some(v)) => ms[1] = v,
            ("--slow-ms", Some(v)) => ms[2] = v,
            _ => {
                eprintln!("usage: mock_device [--port N] [--fast-ms N] [--pace-ms N] [--slow-ms N]");
                std::process::exit(2);
            }
        }
    }
    let lanes = ms.map(|m| m * 1000);
    let keep_alive_us = 10_000_000;
    let listener = TcpListener::bind(("0.0.0.0", port)).expect("bind");
    println!("mock TaskMonitor listening on :{port} (lanes {ms:?} ms)");
    for conn in listener.incoming() {
        let Ok(s) = conn else { continue };
        println!("client {:?}", s.peer_addr());
        std::thread::spawn(move || {
            if let Err(e) = serve(s, lanes, keep_alive_us) {
                println!("client error: {e}");
            }
        });
    }
}
