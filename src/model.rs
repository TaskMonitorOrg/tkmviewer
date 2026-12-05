// SPDX-License-Identifier: GPL-3.0-or-later

//! In-memory model of one session: bounded time series for charts plus the
//! latest snapshots for tables. Fed the same way from a live connection and
//! from a saved session, so every view works for both.
//!
//! [`Model::ingest`] takes one [`Sample`] at a time. Counters that the
//! kernel reports as running totals (disk I/O, /proc/vmstat) are turned into
//! per-second rates from consecutive samples; gauges are stored as they are.
//!
//! # See also
//! - proc(5) for the /proc files behind each payload:
//!   <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - PSI: <https://docs.kernel.org/accounting/psi.html>
//! - /proc/diskstats fields: <https://docs.kernel.org/admin-guide/iostats.html>

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::proto::monitor;
use crate::sample::{Payload, Sample, TimeSource, Times};

/// Points kept per system-wide series (2 h at 1 s sampling).
pub const SERIES_CAP: usize = 7200;
/// Points kept per process or context series.
pub const ENTITY_CAP: usize = 900;
/// Plot points drawn per line; longer windows are thinned.
pub const MAX_PLOT_POINTS: usize = 3000;

/// A bounded time series: the newest `cap` values with their [`Times`].
///
/// Points are kept with all three clocks so the chart axis can switch time
/// source without re-reading anything.
#[derive(Debug, Clone, Default)]
pub struct Series {
    /// Points, oldest first.
    pts: VecDeque<(Times, f64)>,
    /// Most points kept; 0 means [`SERIES_CAP`].
    cap: usize,
}

impl Series {
    /// Creates an empty series.
    ///
    /// # Arguments
    /// * `cap` - Most points kept; older ones are dropped on [`push`](Self::push).
    pub fn with_cap(cap: usize) -> Self {
        Self { pts: VecDeque::new(), cap }
    }

    /// Appends a value, dropping the oldest when the series is full.
    ///
    /// # Arguments
    /// * `t` - When the value was sampled.
    /// * `v` - The value.
    pub fn push(&mut self, t: Times, v: f64) {
        if self.cap == 0 {
            self.cap = SERIES_CAP;
        }
        if self.pts.len() >= self.cap {
            self.pts.pop_front();
        }
        self.pts.push_back((t, v));
    }

    /// The newest value, if any.
    pub fn last(&self) -> Option<f64> {
        self.pts.back().map(|p| p.1)
    }

    /// Number of points held.
    pub fn len(&self) -> usize {
        self.pts.len()
    }

    /// Whether the series has no points.
    pub fn is_empty(&self) -> bool {
        self.pts.is_empty()
    }

    /// Plot points from a start time on.
    ///
    /// # Arguments
    /// * `src` - Clock used for x.
    /// * `from` - Earliest x kept, in seconds of `src`.
    ///
    /// # Returns
    /// `[x, y]` pairs, oldest first.
    pub fn points(&self, src: TimeSource, from: f64) -> Vec<[f64; 2]> {
        self.pts
            .iter()
            .map(|(t, v)| [t.get(src) as f64, *v])
            .filter(|p| p[0] >= from)
            .collect()
    }

    /// Plot points in a time range, thinned for drawing.
    ///
    /// Ranges with more than [`MAX_PLOT_POINTS`] points are split into equal
    /// buckets and the highest point of each bucket is kept, so short spikes
    /// stay visible when a long session is zoomed out.
    ///
    /// # Arguments
    /// * `src` - Clock used for x.
    /// * `from`, `to` - Inclusive x range, in seconds of `src`.
    ///
    /// # Returns
    /// At most [`MAX_PLOT_POINTS`] `[x, y]` pairs, oldest first.
    pub fn points_in(&self, src: TimeSource, from: f64, to: f64) -> Vec<[f64; 2]> {
        let v: Vec<[f64; 2]> = self
            .pts
            .iter()
            .map(|(t, v)| [t.get(src) as f64, *v])
            .filter(|p| p[0] >= from && p[0] <= to)
            .collect();
        if v.len() <= MAX_PLOT_POINTS {
            return v;
        }
        let step = v.len().div_ceil(MAX_PLOT_POINTS);
        v.chunks(step)
            .map(|c| *c.iter().max_by(|a, b| a[1].total_cmp(&b[1])).unwrap_or(&c[0]))
            .collect()
    }

    /// Largest value from a start time on.
    ///
    /// # Arguments
    /// * `src` - Clock used for the time test.
    /// * `from` - Earliest time considered, in seconds of `src`.
    ///
    /// # Returns
    /// The maximum, or `0.0` when no point qualifies.
    pub fn max_in(&self, src: TimeSource, from: f64) -> f64 {
        self.pts
            .iter()
            .filter(|(t, _)| t.get(src) as f64 >= from)
            .map(|p| p.1)
            .fold(0.0, f64::max)
    }
}

/// CPU usage series from /proc/stat (percent).
#[derive(Debug, Default)]
pub struct CpuSeries {
    /// Total busy percentage.
    pub all: Series,
    /// User time percentage.
    pub usr: Series,
    /// System time percentage.
    pub sys: Series,
    /// I/O wait percentage.
    pub iow: Series,
}

impl CpuSeries {
    /// Appends one /proc/stat CPU line (percentages).
    fn push(&mut self, t: Times, c: &monitor::CpuStat) {
        self.all.push(t, c.all as f64);
        self.usr.push(t, c.usr as f64);
        self.sys.push(t, c.sys as f64);
        self.iow.push(t, c.iow as f64);
    }
}

/// Chart history of one process or context.
#[derive(Debug)]
pub struct EntityHistory {
    /// CPU percent.
    pub cpu: Series,
    /// Resident set size, MiB.
    pub rss: Series,
    /// Proportional set size, MiB.
    pub pss: Series,
    /// Monotonic seconds of the last snapshot listing it.
    pub last_seen: u64,
}

impl Default for EntityHistory {
    fn default() -> Self {
        Self::with_cap(ENTITY_CAP)
    }
}

impl EntityHistory {
    /// Empty history keeping up to `cap` points per series.
    pub fn with_cap(cap: usize) -> Self {
        Self { cpu: Series::with_cap(cap), rss: Series::with_cap(cap), pss: Series::with_cap(cap), last_seen: 0 }
    }
}

/// State of one block device from /proc/diskstats.
#[derive(Debug, Default)]
pub struct DiskState {
    /// Newest raw counters.
    pub latest: monitor::DiskStatEntry,
    /// When `latest` was sampled.
    pub latest_t: Times,
    /// Reads completed per second.
    pub reads_ps: f64,
    /// Writes completed per second.
    pub writes_ps: f64,
    /// Share of time with I/O in flight (from `io_spent_ms`), percent.
    pub busy_pct: f64,
    /// History of `busy_pct`.
    pub busy: Series,
    /// History of `reads_ps`.
    pub reads: Series,
    /// History of `writes_ps`.
    pub writes: Series,
}

/// State of one wireless interface from /proc/net/wireless.
#[derive(Debug, Default)]
pub struct WlanState {
    /// Newest raw values.
    pub latest: monitor::WlanInterface,
    /// Link quality.
    pub link: Series,
    /// Signal level, dBm.
    pub level: Series,
    /// Noise level, dBm.
    pub noise: Series,
}

/// VM counters shown as rates, by proto field order.
pub const VM_FIELDS: [&str; 32] = [
    "pgpgin", "pgpgout", "pswpin", "pswpout", "pgmajfault", "pgreuse", "pgsteal_kswapd",
    "pgsteal_direct", "pgsteal_khugepaged", "pgsteal_anon", "pgsteal_file", "pgscan_kswapd",
    "pgscan_direct", "pgscan_khugepaged", "pgscan_direct_throttle", "pgscan_anon", "pgscan_file",
    "oom_kill", "compact_stall", "compact_fail", "compact_success", "thp_fault_alloc",
    "thp_collapse_alloc", "thp_collapse_alloc_failed", "thp_file_alloc", "thp_file_mapped",
    "thp_split_page", "thp_split_page_failed", "thp_zero_page_alloc",
    "thp_zero_page_alloc_failed", "thp_swpout", "thp_swpout_fallback",
];

/// The /proc/vmstat counters of a sample, in [`VM_FIELDS`] order.
///
/// # Arguments
/// * `v` - A vmstat sample.
///
/// # Returns
/// The 32 cumulative counters.
pub fn vm_values(v: &monitor::SysProcVmStat) -> [u64; 32] {
    [
        v.pgpgin, v.pgpgout, v.pswpin, v.pswpout, v.pgmajfault, v.pgreuse, v.pgsteal_kswapd,
        v.pgsteal_direct, v.pgsteal_khugepaged, v.pgsteal_anon, v.pgsteal_file, v.pgscan_kswapd,
        v.pgscan_direct, v.pgscan_khugepaged, v.pgscan_direct_throttle, v.pgscan_anon,
        v.pgscan_file, v.oom_kill, v.compact_stall, v.compact_fail, v.compact_success,
        v.thp_fault_alloc, v.thp_collapse_alloc, v.thp_collapse_alloc_failed, v.thp_file_alloc,
        v.thp_file_mapped, v.thp_split_page, v.thp_split_page_failed, v.thp_zero_page_alloc,
        v.thp_zero_page_alloc_failed, v.thp_swpout, v.thp_swpout_fallback,
    ]
}

/// Everything the views draw for one session.
///
/// Snapshots (`Option<..>` and `Vec<..>` fields) hold the newest sample of
/// each kind for tables; [`Series`] fields hold chart history.
#[derive(Debug, Default)]
pub struct Model {
    /// Points kept per system-wide series (0 = [`SERIES_CAP`]).
    pub series_cap: usize,
    /// Points kept per process/context series (0 = [`ENTITY_CAP`]).
    pub entity_cap: usize,
    /// Samples ingested so far.
    pub samples: u64,
    /// Times of the newest sample (by monotonic clock).
    pub last_times: Option<Times>,
    /// Times of the first sample ingested.
    pub first_times: Option<Times>,

    // CPU
    /// Newest /proc/stat sample.
    pub cpu: Option<monitor::SysProcStat>,
    /// All-CPU usage history.
    pub cpu_total: CpuSeries,
    /// Per-core total usage history, by core index.
    pub cpu_cores: BTreeMap<usize, Series>,

    // Memory
    /// Newest /proc/meminfo sample.
    pub mem: Option<monitor::SysProcMemInfo>,
    /// Memory in use (total minus available), percent of total.
    pub mem_used_pct: Series,
    /// Swap in use, percent of swap total (0 without swap).
    pub swap_used_pct: Series,
    /// MemAvailable, MiB.
    pub mem_avail_mb: Series,
    /// Cached, MiB.
    pub mem_cached_mb: Series,
    /// Active, MiB.
    pub mem_active_mb: Series,
    /// Inactive, MiB.
    pub mem_inactive_mb: Series,
    /// Slab, MiB.
    pub mem_slab_mb: Series,

    // Pressure
    /// Newest PSI sample.
    pub psi: Option<monitor::SysProcPressure>,
    /// CPU "some" avg10, percent.
    pub psi_cpu_some: Series,
    /// Memory "some" avg10, percent.
    pub psi_mem_some: Series,
    /// Memory "full" avg10, percent.
    pub psi_mem_full: Series,
    /// I/O "some" avg10, percent.
    pub psi_io_some: Series,
    /// I/O "full" avg10, percent.
    pub psi_io_full: Series,

    // Process events
    /// Newest process event counters.
    pub proc_event: Option<monitor::ProcEvent>,
    /// `fork_count` of each ProcEvent sample.
    pub ev_fork: Series,
    /// `exec_count` of each ProcEvent sample.
    pub ev_exec: Series,
    /// `exit_count` of each ProcEvent sample.
    pub ev_exit: Series,

    // Processes
    /// Process list of the newest ProcInfo sample.
    pub procs: Vec<monitor::ProcInfoEntry>,
    /// When `procs` was sampled.
    pub procs_t: Times,
    /// History per PID, for processes in the newest list.
    pub proc_hist: HashMap<u32, EntityHistory>,
    /// Newest taskstats accounting per PID (pruned after 10 min).
    pub proc_acct: HashMap<u32, (monitor::ProcAcct, Times)>,

    // Contexts
    /// Context list of the newest ContextInfo sample.
    pub contexts: Vec<monitor::ContextInfoEntry>,
    /// History per context id.
    pub ctx_hist: HashMap<u64, EntityHistory>,

    // I/O
    /// Block devices by name.
    pub disks: BTreeMap<String, DiskState>,
    /// Wireless interfaces by name.
    pub wlan: BTreeMap<String, WlanState>,

    // VM / buddy
    /// Newest /proc/vmstat sample and its time.
    pub vm: Option<(monitor::SysProcVmStat, Times)>,
    /// Per-second rates of the [`VM_FIELDS`] counters.
    pub vm_rates: [f64; 32],
    /// Major page faults per second.
    pub vm_majfault: Series,
    /// Pages swapped in per second.
    pub vm_swpin: Series,
    /// Pages swapped out per second.
    pub vm_swpout: Series,
    /// KiB paged in per second (pgpgin).
    pub vm_pgin: Series,
    /// KiB paged out per second (pgpgout).
    pub vm_pgout: Series,
    /// Newest /proc/buddyinfo rows (node, zone, free blocks per order).
    pub buddy: Vec<monitor::BuddyInfo>,
}

/// KiB (as /proc reports memory) to MiB.
fn kb_to_mb(v: u64) -> f64 {
    v as f64 / 1024.0
}

/// Seconds between two samples, preferring the device's monotonic clock.
///
/// Falls back to the host receive clock when the monotonic seconds are equal
/// (two samples in the same second).
fn dt(a: Times, b: Times) -> f64 {
    let m = b.monotonic.saturating_sub(a.monotonic);
    if m > 0 {
        return m as f64;
    }
    b.receive.saturating_sub(a.receive) as f64
}

/// Per-second rate of a cumulative counter.
///
/// # Arguments
/// * `prev`, `cur` - Counter at the previous and current sample.
/// * `secs` - Seconds between them.
///
/// # Returns
/// `(cur - prev) / secs`; `0.0` when `secs` is not positive or the counter
/// went backwards (device reboot, counter reset).
fn rate(prev: u64, cur: u64, secs: f64) -> f64 {
    if secs <= 0.0 { 0.0 } else { cur.saturating_sub(prev) as f64 / secs }
}

impl Model {
    /// Model with the live caps ([`SERIES_CAP`], [`ENTITY_CAP`]).
    pub fn new() -> Self {
        Self::with_caps(SERIES_CAP, ENTITY_CAP)
    }

    /// A model with explicit caps.
    ///
    /// Saved sessions use large caps because they only ingest the window
    /// being shown.
    ///
    /// # Arguments
    /// * `series` - Points kept per system-wide series.
    /// * `entity` - Points kept per process or context series.
    pub fn with_caps(series: usize, entity: usize) -> Self {
        let mut m = Self { series_cap: series, entity_cap: entity, ..Default::default() };
        for s in [
            &mut m.cpu_total.all, &mut m.cpu_total.usr, &mut m.cpu_total.sys, &mut m.cpu_total.iow,
            &mut m.mem_used_pct, &mut m.swap_used_pct, &mut m.mem_avail_mb, &mut m.mem_cached_mb,
            &mut m.mem_active_mb, &mut m.mem_inactive_mb, &mut m.mem_slab_mb,
            &mut m.psi_cpu_some, &mut m.psi_mem_some, &mut m.psi_mem_full, &mut m.psi_io_some, &mut m.psi_io_full,
            &mut m.ev_fork, &mut m.ev_exec, &mut m.ev_exit,
            &mut m.vm_majfault, &mut m.vm_swpin, &mut m.vm_swpout, &mut m.vm_pgin, &mut m.vm_pgout,
        ] {
            *s = Series::with_cap(series);
        }
        m
    }

    /// Adds one sample to the model.
    ///
    /// Updates the snapshot for the sample's payload type and appends to its
    /// series. Rates need a previous sample of the same type, so the first
    /// disk or vmstat sample only sets the baseline. Processes and contexts
    /// missing from a new snapshot lose their history.
    ///
    /// # Arguments
    /// * `s` - The sample, live or read from the database.
    pub fn ingest(&mut self, s: &Sample) {
        if self.series_cap == 0 {
            self.series_cap = SERIES_CAP;
        }
        if self.entity_cap == 0 {
            self.entity_cap = ENTITY_CAP;
        }
        let (sc, ec) = (self.series_cap, self.entity_cap);
        let t = s.times;
        self.samples += 1;
        self.first_times.get_or_insert(t);
        if self.last_times.is_none_or(|l| t.monotonic >= l.monotonic) {
            self.last_times = Some(t);
        }
        match &s.payload {
            Payload::SysProcStat(st) => {
                if let Some(c) = &st.cpu {
                    self.cpu_total.push(t, c);
                }
                for (i, c) in st.core.iter().enumerate() {
                    self.cpu_cores.entry(i).or_insert_with(|| Series::with_cap(sc)).push(t, c.all as f64);
                }
                self.cpu = Some(st.clone());
            }
            Payload::SysProcMemInfo(m) => {
                if m.mem_total > 0 {
                    let used = m.mem_total.saturating_sub(m.mem_available) as f64 / m.mem_total as f64 * 100.0;
                    self.mem_used_pct.push(t, used);
                }
                if m.swap_total > 0 {
                    let used = m.swap_total.saturating_sub(m.swap_free) as f64 / m.swap_total as f64 * 100.0;
                    self.swap_used_pct.push(t, used);
                } else {
                    self.swap_used_pct.push(t, 0.0);
                }
                self.mem_avail_mb.push(t, kb_to_mb(m.mem_available));
                self.mem_cached_mb.push(t, kb_to_mb(m.mem_cached));
                self.mem_active_mb.push(t, kb_to_mb(m.active));
                self.mem_inactive_mb.push(t, kb_to_mb(m.inactive));
                self.mem_slab_mb.push(t, kb_to_mb(m.slab));
                self.mem = Some(*m);
            }
            Payload::SysProcPressure(p) => {
                let a = |d: &Option<monitor::PsiData>| d.as_ref().map(|d| d.avg10 as f64).unwrap_or(0.0);
                self.psi_cpu_some.push(t, a(&p.cpu_some));
                self.psi_mem_some.push(t, a(&p.mem_some));
                self.psi_mem_full.push(t, a(&p.mem_full));
                self.psi_io_some.push(t, a(&p.io_some));
                self.psi_io_full.push(t, a(&p.io_full));
                self.psi = Some(*p);
            }
            Payload::ProcEvent(e) => {
                self.ev_fork.push(t, e.fork_count as f64);
                self.ev_exec.push(t, e.exec_count as f64);
                self.ev_exit.push(t, e.exit_count as f64);
                self.proc_event = Some(*e);
            }
            Payload::ProcInfo(p) => {
                for e in &p.entry {
                    let h = self.proc_hist.entry(e.pid).or_insert_with(|| EntityHistory::with_cap(ec));
                    h.cpu.push(t, e.cpu_percent as f64);
                    h.rss.push(t, kb_to_mb(e.mem_rss));
                    h.pss.push(t, kb_to_mb(e.mem_pss));
                    h.last_seen = t.monotonic;
                }
                // Forget processes gone from the latest snapshot.
                let alive: std::collections::HashSet<u32> = p.entry.iter().map(|e| e.pid).collect();
                self.proc_hist.retain(|pid, _| alive.contains(pid));
                self.procs = p.entry.clone();
                self.procs_t = t;
            }
            Payload::ProcAcct(a) => {
                self.proc_acct.insert(a.ac_pid, (a.clone(), t));
                if self.proc_acct.len() > 8192 {
                    let newest = self.proc_acct.values().map(|(_, t)| t.monotonic).max().unwrap_or(0);
                    self.proc_acct.retain(|_, (_, t)| t.monotonic + 600 >= newest);
                }
            }
            Payload::ContextInfo(c) => {
                for e in &c.entry {
                    let h = self.ctx_hist.entry(e.ctx_id).or_insert_with(|| EntityHistory::with_cap(ec));
                    h.cpu.push(t, e.total_cpu_percent as f64);
                    h.rss.push(t, kb_to_mb(e.total_mem_rss));
                    h.pss.push(t, kb_to_mb(e.total_mem_pss));
                    h.last_seen = t.monotonic;
                }
                let alive: std::collections::HashSet<u64> = c.entry.iter().map(|e| e.ctx_id).collect();
                self.ctx_hist.retain(|id, _| alive.contains(id));
                self.contexts = c.entry.clone();
            }
            Payload::SysProcDiskStats(d) => {
                for e in &d.disk {
                    let st = self.disks.entry(e.name.clone()).or_insert_with(|| DiskState {
                        busy: Series::with_cap(sc),
                        reads: Series::with_cap(sc),
                        writes: Series::with_cap(sc),
                        ..Default::default()
                    });
                    if st.latest_t != Times::default() {
                        let secs = dt(st.latest_t, t);
                        if secs > 0.0 {
                            st.reads_ps = rate(st.latest.reads_completed, e.reads_completed, secs);
                            st.writes_ps = rate(st.latest.writes_completed, e.writes_completed, secs);
                            st.busy_pct = (rate(st.latest.io_spent_ms, e.io_spent_ms, secs) / 10.0).min(100.0);
                            st.busy.push(t, st.busy_pct);
                            st.reads.push(t, st.reads_ps);
                            st.writes.push(t, st.writes_ps);
                        }
                    }
                    st.latest = e.clone();
                    st.latest_t = t;
                }
            }
            Payload::SysProcWireless(w) => {
                for f in &w.ifw {
                    let st = self.wlan.entry(f.name.clone()).or_insert_with(|| WlanState {
                        link: Series::with_cap(sc),
                        level: Series::with_cap(sc),
                        noise: Series::with_cap(sc),
                        ..Default::default()
                    });
                    st.link.push(t, f.quality_link as f64);
                    st.level.push(t, f.quality_level as f64);
                    st.noise.push(t, f.quality_noise as f64);
                    st.latest = f.clone();
                }
            }
            Payload::SysProcVmStat(v) => {
                if let Some((prev, pt)) = &self.vm {
                    let secs = dt(*pt, t);
                    if secs > 0.0 {
                        let a = vm_values(prev);
                        let b = vm_values(v);
                        for k in 0..32 {
                            self.vm_rates[k] = rate(a[k], b[k], secs);
                        }
                        self.vm_pgin.push(t, self.vm_rates[0]);
                        self.vm_pgout.push(t, self.vm_rates[1]);
                        self.vm_swpin.push(t, self.vm_rates[2]);
                        self.vm_swpout.push(t, self.vm_rates[3]);
                        self.vm_majfault.push(t, self.vm_rates[4]);
                    }
                }
                self.vm = Some((*v, t));
            }
            Payload::SysProcBuddyInfo(b) => {
                self.buddy = b.node.clone();
            }
        }
    }

    /// Latest x value on the chosen time axis.
    ///
    /// # Arguments
    /// * `src` - Clock of the axis.
    ///
    /// # Returns
    /// Seconds on that clock of the newest sample, or `0.0` before any.
    pub fn now_x(&self, src: TimeSource) -> f64 {
        self.last_times.map(|t| t.get(src) as f64).unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(m: u64) -> Times {
        Times { system: 1_700_000_000 + m, monotonic: m, receive: 1_700_000_000 + m }
    }

    #[test]
    fn disk_rates_from_cumulative_counters() {
        let mut m = Model::new();
        let disk = |r, busy| monitor::DiskStatEntry {
            name: "sda".into(),
            reads_completed: r,
            io_spent_ms: busy,
            ..Default::default()
        };
        for (sec, r, busy) in [(10, 100, 0), (12, 300, 1000)] {
            m.ingest(&Sample {
                times: t(sec),
                payload: Payload::SysProcDiskStats(monitor::SysProcDiskStats { disk: vec![disk(r, busy)] }),
            });
        }
        let d = &m.disks["sda"];
        assert_eq!(d.reads_ps, 100.0);
        assert_eq!(d.busy_pct, 50.0);
    }

    #[test]
    fn series_is_bounded() {
        let mut s = Series::with_cap(3);
        for i in 0..10 {
            s.push(t(i), i as f64);
        }
        assert_eq!(s.len(), 3);
        assert_eq!(s.points(TimeSource::Monotonic, 0.0)[0], [7.0, 7.0]);
    }

    #[test]
    fn process_list_follows_each_proc_info() {
        let list = |pids: &[u32]| monitor::ProcInfo {
            entry: pids.iter().map(|&pid| monitor::ProcInfoEntry { pid, ..Default::default() }).collect(),
        };
        let mut m = Model::new();
        m.ingest(&Sample { times: t(2), payload: Payload::ProcInfo(list(&[1, 2, 3])) });
        m.ingest(&Sample { times: t(4), payload: Payload::ProcInfo(list(&[1, 3, 7])) });
        let pids: Vec<u32> = m.procs.iter().map(|p| p.pid).collect();
        assert_eq!(pids, [1, 3, 7], "new processes appear, exited ones go");
        assert!(!m.proc_hist.contains_key(&2));
    }
}
