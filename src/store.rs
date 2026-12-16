// SPDX-License-Identifier: GPL-3.0-or-later

//! Session storage in the exact schema TkmReader writes (TkmReader 1.6.7,
//! `Query::createTables`), so recorded sessions stay readable by TkmReader-era
//! tools and the GTK TkmViewer.
//!
//! Two backends hold the same tables ([`DbTarget`]):
//! - an SQLite file, as TkmReader writes it;
//! - a PostgreSQL database, as TkmCollector writes it (see [`pg`]), so the
//!   viewer and the collector can record into, and read from, one server.
//!
//! - [`Recorder`] runs on its own thread, records one session per live
//!   connection and batches inserts in a transaction about once a second.
//! - [`list_sessions`] / [`load_session`] read any TkmReader or TkmCollector
//!   database back.
//!
//! # Schema
//! `tkmDevices` and `tkmSessions` describe who was recorded and when; one
//! table per data source (`tkmSysProcStat`, `tkmProcInfo`, ...) holds the
//! samples. Every data row has the three clock columns (`SystemTime`,
//! `MonotonicTime`, `ReceiveTime`), the data columns listed in [`cols`] and
//! the owning `SessionId`. List payloads (process list, per-core CPU, disks,
//! ...) are stored one row per list entry with the same timestamps.
//! `tkmLogs` (LibTaskMonitor v1.2.0, `CPID` since v1.3.0, microseconds since
//! v1.4.1) holds one row per log entry, with the `LogEntry` fields and the
//! entry's own device times (see [`cols::LOGS`]);
//! [`reinit`] drops and recreates every table.
//!
//! # See also
//! - TkmReader (C++ reference implementation of this schema), part of the
//!   TaskMonitor project: <https://gitlab.com/taskmonitor>
//! - TkmCollector (C++ reference for the PostgreSQL tables):
//!   <https://gitlab.com/taskmonitor/tkm-collector>
//! - rusqlite: <https://docs.rs/rusqlite>

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};

use crate::client::DeviceTarget;
use crate::hash::device_hash;
use crate::proto::{logger, monitor};
use crate::sample::{Payload, Sample, Times};

mod pg;

/// A storage error from either backend.
#[derive(Debug)]
pub enum Error {
    /// SQLite error.
    Sqlite(rusqlite::Error),
    /// PostgreSQL error (connection, authentication or statement).
    Postgres(postgres::Error),
    /// Anything else, such as an unsupported column type.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "{e}"),
            Error::Postgres(e) => match e.as_db_error() {
                Some(db) => write!(f, "{}", db.message()),
                None => write!(f, "{e}"),
            },
            Error::Other(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}

impl From<postgres::Error> for Error {
    fn from(e: postgres::Error) -> Self {
        Error::Postgres(e)
    }
}

/// Result of the storage functions.
pub type Result<T> = std::result::Result<T, Error>;

/// Connection details of a PostgreSQL server.
///
/// The password is kept here while the app runs; the settings file stores
/// it only when the user asks for that (see `Settings::pg_remember`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PgConfig {
    /// Server host name or address.
    pub host: String,
    /// Server TCP port.
    pub port: u16,
    /// Database name.
    pub dbname: String,
    /// User name.
    pub user: String,
    /// Password; empty for none (trust or peer authentication).
    pub password: String,
}

impl Default for PgConfig {
    fn default() -> Self {
        Self {
            host: "localhost".into(),
            port: 5432,
            dbname: "taskmonitor".into(),
            user: String::new(),
            password: String::new(),
        }
    }
}

impl PgConfig {
    /// Parses a `postgresql://[user[:password]@]host[:port][/dbname]` URL.
    ///
    /// # Returns
    /// The configuration (missing parts keep their defaults), or `None`
    /// when `s` is not a PostgreSQL URL.
    pub fn from_url(s: &str) -> Option<Self> {
        if !(s.starts_with("postgres://") || s.starts_with("postgresql://")) {
            return None;
        }
        let c: postgres::Config = s.parse().ok()?;
        let mut out = Self::default();
        if let Some(postgres::config::Host::Tcp(h)) = c.get_hosts().first() {
            out.host = h.clone();
        }
        if let Some(p) = c.get_ports().first() {
            out.port = *p;
        }
        if let Some(d) = c.get_dbname() {
            out.dbname = d.into();
        }
        if let Some(u) = c.get_user() {
            out.user = u.into();
        }
        if let Some(p) = c.get_password() {
            out.password = String::from_utf8_lossy(p).into_owned();
        }
        Some(out)
    }
}

/// Where sessions are stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DbTarget {
    /// An SQLite file (TkmReader schema).
    Sqlite(PathBuf),
    /// A PostgreSQL database (TkmCollector schema).
    Postgres(PgConfig),
}

impl DbTarget {
    /// Parses a command-line database: a `postgresql://` URL (see
    /// [`PgConfig::from_url`]) or else an SQLite file path.
    ///
    /// A URL without a password takes it from the `PGPASSWORD` environment
    /// variable, so it need not appear on the command line.
    pub fn from_arg(s: &str) -> Self {
        match PgConfig::from_url(s) {
            Some(mut c) => {
                if c.password.is_empty() {
                    c.password = std::env::var("PGPASSWORD").unwrap_or_default();
                }
                DbTarget::Postgres(c)
            }
            None => DbTarget::Sqlite(PathBuf::from(s)),
        }
    }

    /// Short name for labels: the file name, or `dbname on host:port`.
    pub fn label(&self) -> String {
        match self {
            DbTarget::Sqlite(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()),
            DbTarget::Postgres(c) => format!("{} on {}:{}", c.dbname, c.host, c.port),
        }
    }

    /// Full description for tooltips: the path, or `user@host:port/dbname`.
    pub fn detail(&self) -> String {
        match self {
            DbTarget::Sqlite(p) => p.display().to_string(),
            DbTarget::Postgres(c) => format!("PostgreSQL {}@{}:{}/{}", c.user, c.host, c.port, c.dbname),
        }
    }
}

/// `CREATE TABLE` statements, verbatim from TkmReader's Query::createTables
/// (SQLite3), plus `tkmLogs` for the LibTaskMonitor log entries (v1.2.0,
/// `CPID` since v1.3.0, `SystemTimeUsec` and `MonotonicTimeUsec` since
/// v1.4.1); `tkmProcInfo.CPID` (`nstgid`) since v1.4.0.
pub const CREATE_TABLES: &str = "\
CREATE TABLE IF NOT EXISTS tkmDevices (Id INTEGER PRIMARY KEY, Hash TEXT NOT NULL, Name TEXT NOT NULL, Address TEXT NOT NULL, Port INTEGER NOT NULL);\
CREATE TABLE IF NOT EXISTS tkmSessions (Id INTEGER PRIMARY KEY, Name TEXT NOT NULL, Hash TEXT NOT NULL, CoreCount INTEGER NOT NULL, StartTimestamp INTEGER NOT NULL, EndTimestamp INTEGER NOT NULL, Device INTEGER NOT NULL, CONSTRAINT KFDevice FOREIGN KEY(Device) REFERENCES tkmDevices(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmProcEvent (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, ForkCount INTEGER NOT NULL, ExecCount INTEGER NOT NULL, ExitCount INTEGER NOT NULL, UIdCount INTEGER NOT NULL, GIdCount INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmSysProcStat (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, CPUStatName TEXT NOT NULL, CPUStatAll INTEGER NOT NULL, CPUStatUsr INTEGER NOT NULL, CPUStatSys INTEGER NOT NULL, CPUStatIow INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmSysProcMemInfo (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, MemTotal INTEGER NOT NULL, MemFree INTEGER NOT NULL, MemAvail INTEGER NOT NULL, MemCached INTEGER NOT NULL, MemAvailPercent INTEGER NOT NULL, Active INTEGER NOT NULL, Inactive INTEGER NOT NULL, Slab INTEGER NOT NULL, KReclaimable INTEGER NOT NULL, SReclaimable INTEGER NOT NULL, SUnreclaim INTEGER NOT NULL, KernelStack INTEGER NOT NULL, SwapTotal INTEGER NOT NULL, SwapFree INTEGER NOT NULL, SwapCached INTEGER NOT NULL, SwapFreePercent INTEGER NOT NULL, CmaTotal INTEGER NOT NULL, CmaFree INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmSysProcDiskStats (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, Major INTEGER NOT NULL, Minor INTEGER NOT NULL, Name TEXT NOT NULL, ReadsCompleted INTEGER NOT NULL, ReadsMerged INTEGER NOT NULL, ReadsSpent INTEGER NOT NULL, WritesCompleted INTEGER NOT NULL, WritesMerged INTEGER NOT NULL, WritesSpent INTEGER NOT NULL, IOInProgress INTEGER NOT NULL, IOSpent INTEGER NOT NULL, IOWeightedMs INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmSysProcPressure (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, CPUSomeAvg10 REAL NOT NULL, CPUSomeAvg60 REAL NOT NULL, CPUSomeAvg300 REAL NOT NULL, CPUSomeTotal INTEGER NOT NULL, CPUFullAvg10 REAL NOT NULL, CPUFullAvg60 REAL NOT NULL, CPUFullAvg300 REAL NOT NULL, CPUFullTotal INTEGER NOT NULL, MEMSomeAvg10 REAL NOT NULL, MEMSomeAvg60 REAL NOT NULL, MEMSomeAvg300 REAL NOT NULL, MEMSomeTotal INTEGER NOT NULL, MEMFullAvg10 REAL NOT NULL, MEMFullAvg60 REAL NOT NULL, MEMFullAvg300 REAL NOT NULL, MEMFullTotal INTEGER NOT NULL, IOSomeAvg10 REAL NOT NULL, IOSomeAvg60 REAL NOT NULL, IOSomeAvg300 REAL NOT NULL, IOSomeTotal INTEGER NOT NULL, IOFullAvg10 REAL NOT NULL, IOFullAvg60 REAL NOT NULL, IOFullAvg300 REAL NOT NULL, IOFullTotal INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmSysProcVMStat (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, PGpgin INTEGER NOT NULL, PGpgout INTEGER NOT NULL, PSwpin INTEGER NOT NULL, PSwpout INTEGER NOT NULL, PGmajfault INTEGER NOT NULL, PGreuse INTEGER NOT NULL, PGStealKswapd INTEGER NOT NULL, PGStealDirect INTEGER NOT NULL, PGStealKhugepaged INTEGER NOT NULL, PGStealAnon INTEGER NOT NULL, PGStealFile INTEGER NOT NULL, PGScanKswapd INTEGER NOT NULL, PGScanDirect INTEGER NOT NULL, PGScanKhugepaged INTEGER NOT NULL, PGScanDirectThrottle INTEGER NOT NULL, PGScanAnon INTEGER NOT NULL, PGScanFile INTEGER NOT NULL, OOMKill INTEGER NOT NULL, CompactStall INTEGER NOT NULL, CompactFail INTEGER NOT NULL, CompactSuccess INTEGER NOT NULL, ThpFaultAlloc INTEGER NOT NULL, ThpCollapseAlloc INTEGER NOT NULL, ThpCollapseAllocFailed INTEGER NOT NULL, ThpFileAlloc INTEGER NOT NULL, ThpFileMapped INTEGER NOT NULL, ThpSplitPage INTEGER NOT NULL, ThpSplitPageFailed INTEGER NOT NULL, ThpZeroPageAlloc INTEGER NOT NULL, ThpZeroPageAllocFailed INTEGER NOT NULL, ThpSwpout INTEGER NOT NULL, ThpSwpoutFallback INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmProcAcct (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, AcComm TEXT NOT NULL, AcUid INTEGER NOT NULL, AcGid INTEGER NOT NULL, AcPid INTEGER NOT NULL, AcPPid INTEGER NOT NULL, AcUTime INTEGER NOT NULL, AcSTime INTEGER NOT NULL, CpuCount INTEGER NOT NULL, CpuRunRealTotal INTEGER NOT NULL, CpuRunVirtualTotal INTEGER NOT NULL, CpuDelayTotal INTEGER NOT NULL, CpuDelayAverage INTEGER NOT NULL, CoreMem INTEGER NOT NULL, VirtMem INTEGER NOT NULL, HiwaterRss INTEGER NOT NULL, HiwaterVm INTEGER NOT NULL, Nvcsw INTEGER NOT NULL, Nivcsw INTEGER NOT NULL, SwapinCount INTEGER NOT NULL, SwapinDelayTotal INTEGER NOT NULL, SwapinDelayAverage INTEGER NOT NULL, BlkIOCount INTEGER NOT NULL, BlkIODelayTotal INTEGER NOT NULL, BlkIODelayAverage INTEGER NOT NULL, IOStorageReadBytes INTEGER NOT NULL, IOStorageWriteBytes INTEGER NOT NULL, IOReadChar INTEGER NOT NULL, IOWriteChar INTEGER NOT NULL, IOReadSyscalls INTEGER NOT NULL, IOWriteSyscalls INTEGER NOT NULL, FreePagesCount INTEGER NOT NULL, FreePagesDelayTotal INTEGER NOT NULL, FreePagesDelayAverage INTEGER NOT NULL, ThrashingCount INTEGER NOT NULL, ThrashingDelayTotal INTEGER NOT NULL, ThrashingDelayAverage INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmProcInfo (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, Comm TEXT NOT NULL, PID INTEGER NOT NULL, PPID INTEGER NOT NULL, CPID INTEGER NOT NULL, ContextId TEXT NOT NULL, ContextName TEXT NOT NULL, CpuTime INTEGER NOT NULL, CpuPercent INTEGER NOT NULL, MemRSS INTEGER NOT NULL, MemPSS INTEGER NOT NULL, FDCount INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmContextInfo (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, ContextId TEXT NOT NULL, ContextName TEXT NOT NULL, TotalCpuTime INTEGER NOT NULL, TotalCpuPercent INTEGER NOT NULL, TotalMemRSS INTEGER NOT NULL, TotalMemPSS INTEGER NOT NULL, TotalFDCount INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmSysProcBuddyInfo (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, Name TEXT NOT NULL, Zone TEXT NOT NULL, Data TEXT NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmSysProcWireless (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, Name TEXT NOT NULL, Status TEXT NOT NULL, QualityLink INTEGER NOT NULL, QualityLevel INTEGER NOT NULL, QualityNoise INTEGER NOT NULL, DiscardedNWId INTEGER NOT NULL, DiscardedCrypt INTEGER NOT NULL, DiscardedFrag INTEGER NOT NULL, DiscardedRetry INTEGER NOT NULL, DiscardedMisc INTEGER NOT NULL, MissedBeacon INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);\
CREATE TABLE IF NOT EXISTS tkmLogs (Id INTEGER PRIMARY KEY, SystemTime INTEGER NOT NULL, MonotonicTime INTEGER NOT NULL, ReceiveTime INTEGER NOT NULL, AppName TEXT NOT NULL, PID INTEGER NOT NULL, CPID INTEGER NOT NULL, ContextId TEXT NOT NULL, Priority INTEGER NOT NULL, Message TEXT NOT NULL, SystemTimeUsec INTEGER NOT NULL, MonotonicTimeUsec INTEGER NOT NULL, SessionId INTEGER NOT NULL, CONSTRAINT KFSession FOREIGN KEY(SessionId) REFERENCES tkmSessions(Id) ON DELETE CASCADE);";

/// Data columns of each table, between the three time columns and SessionId.
///
/// The order matches the `CREATE TABLE` statements in [`CREATE_TABLES`] and
/// the value order produced by [`rows_of`].
pub mod cols {
    /// `tkmProcEvent` columns.
    pub const PROC_EVENT: &[&str] = &["ForkCount", "ExecCount", "ExitCount", "UIdCount", "GIdCount"];
    /// `tkmSysProcStat` columns.
    pub const SYS_PROC_STAT: &[&str] =
        &["CPUStatName", "CPUStatAll", "CPUStatUsr", "CPUStatSys", "CPUStatIow"];
    /// `tkmSysProcMemInfo` columns (values in KiB, percentages as integers).
    pub const SYS_PROC_MEM_INFO: &[&str] = &[
        "MemTotal", "MemFree", "MemAvail", "MemCached", "MemAvailPercent", "Active", "Inactive",
        "Slab", "KReclaimable", "SReclaimable", "SUnreclaim", "KernelStack", "SwapTotal",
        "SwapFree", "SwapCached", "SwapFreePercent", "CmaTotal", "CmaFree",
    ];
    /// `tkmSysProcDiskStats` columns (cumulative /proc/diskstats counters).
    pub const SYS_PROC_DISK_STATS: &[&str] = &[
        "Major", "Minor", "Name", "ReadsCompleted", "ReadsMerged", "ReadsSpent",
        "WritesCompleted", "WritesMerged", "WritesSpent", "IOInProgress", "IOSpent",
        "IOWeightedMs",
    ];
    /// `tkmSysProcPressure` columns (PSI averages and totals).
    pub const SYS_PROC_PRESSURE: &[&str] = &[
        "CPUSomeAvg10", "CPUSomeAvg60", "CPUSomeAvg300", "CPUSomeTotal", "CPUFullAvg10",
        "CPUFullAvg60", "CPUFullAvg300", "CPUFullTotal", "MEMSomeAvg10", "MEMSomeAvg60",
        "MEMSomeAvg300", "MEMSomeTotal", "MEMFullAvg10", "MEMFullAvg60", "MEMFullAvg300",
        "MEMFullTotal", "IOSomeAvg10", "IOSomeAvg60", "IOSomeAvg300", "IOSomeTotal",
        "IOFullAvg10", "IOFullAvg60", "IOFullAvg300", "IOFullTotal",
    ];
    /// `tkmSysProcVMStat` columns (cumulative /proc/vmstat counters).
    pub const SYS_PROC_VM_STAT: &[&str] = &[
        "PGpgin", "PGpgout", "PSwpin", "PSwpout", "PGmajfault", "PGreuse", "PGStealKswapd",
        "PGStealDirect", "PGStealKhugepaged", "PGStealAnon", "PGStealFile", "PGScanKswapd",
        "PGScanDirect", "PGScanKhugepaged", "PGScanDirectThrottle", "PGScanAnon", "PGScanFile",
        "OOMKill", "CompactStall", "CompactFail", "CompactSuccess", "ThpFaultAlloc",
        "ThpCollapseAlloc", "ThpCollapseAllocFailed", "ThpFileAlloc", "ThpFileMapped",
        "ThpSplitPage", "ThpSplitPageFailed", "ThpZeroPageAlloc", "ThpZeroPageAllocFailed",
        "ThpSwpout", "ThpSwpoutFallback",
    ];
    /// `tkmProcAcct` columns (taskstats fields).
    pub const PROC_ACCT: &[&str] = &[
        "AcComm", "AcUid", "AcGid", "AcPid", "AcPPid", "AcUTime", "AcSTime", "CpuCount",
        "CpuRunRealTotal", "CpuRunVirtualTotal", "CpuDelayTotal", "CpuDelayAverage", "CoreMem",
        "VirtMem", "HiwaterRss", "HiwaterVm", "Nvcsw", "Nivcsw", "SwapinCount",
        "SwapinDelayTotal", "SwapinDelayAverage", "BlkIOCount", "BlkIODelayTotal",
        "BlkIODelayAverage", "IOStorageReadBytes", "IOStorageWriteBytes", "IOReadChar",
        "IOWriteChar", "IOReadSyscalls", "IOWriteSyscalls", "FreePagesCount",
        "FreePagesDelayTotal", "FreePagesDelayAverage", "ThrashingCount", "ThrashingDelayTotal",
        "ThrashingDelayAverage",
    ];
    /// `tkmProcInfo` columns: the `monitor::ProcInfoEntry` fields. `CPID`
    /// holds `nstgid` (LibTaskMonitor v1.4.0), the process id in the
    /// process's own pid namespace, as `CPID` does in `tkmLogs`.
    pub const PROC_INFO: &[&str] = &[
        "Comm", "PID", "PPID", "CPID", "ContextId", "ContextName", "CpuTime", "CpuPercent", "MemRSS",
        "MemPSS", "FDCount",
    ];
    /// `tkmContextInfo` columns.
    pub const CONTEXT_INFO: &[&str] = &[
        "ContextId", "ContextName", "TotalCpuTime", "TotalCpuPercent", "TotalMemRSS",
        "TotalMemPSS", "TotalFDCount",
    ];
    /// `tkmSysProcBuddyInfo` columns (`Data` holds the free counts per order, space separated).
    pub const SYS_PROC_BUDDY_INFO: &[&str] = &["Name", "Zone", "Data"];
    /// `tkmSysProcWireless` columns.
    pub const SYS_PROC_WIRELESS: &[&str] = &[
        "Name", "Status", "QualityLink", "QualityLevel", "QualityNoise", "DiscardedNWId",
        "DiscardedCrypt", "DiscardedFrag", "DiscardedRetry", "DiscardedMisc", "MissedBeacon",
    ];
    /// `tkmLogs` columns: the `logger::LogEntry` fields. `PID` is the
    /// process id in the root pid namespace, `CPID` (LibTaskMonitor v1.3.0)
    /// the same process as the logger saw it in its own pid namespace. The entry's own
    /// `system_time_sec` and `monotonic_time_sec` are stored in the
    /// `SystemTime` and `MonotonicTime` columns, and their microsecond parts
    /// `system_time_usec` and `monotonic_time_usec` (LibTaskMonitor v1.4.1)
    /// in `SystemTimeUsec` and `MonotonicTimeUsec`; `Priority` is the
    /// `LogEntry.Priority` value (0 fatal, 1 error, 2 warn, 3 notice, 4 info,
    /// 5 debug, 6 verbose), so `Priority <= 2` selects warnings and worse;
    /// `ContextId` is text, as in `tkmProcInfo`, because it is a `uint64`.
    pub const LOGS: &[&str] =
        &["AppName", "PID", "CPID", "ContextId", "Priority", "Message", "SystemTimeUsec", "MonotonicTimeUsec"];
}

/// A data table of the schema, one per TaskMonitor data source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    /// `tkmProcEvent`
    ProcEvent,
    /// `tkmSysProcStat` (list: all-CPU and per-core rows)
    SysProcStat,
    /// `tkmSysProcMemInfo`
    SysProcMemInfo,
    /// `tkmSysProcDiskStats` (list: one row per disk)
    SysProcDiskStats,
    /// `tkmSysProcPressure`
    SysProcPressure,
    /// `tkmSysProcVMStat`
    SysProcVmStat,
    /// `tkmProcAcct` (one row per process accounting record)
    ProcAcct,
    /// `tkmProcInfo` (list: one row per process)
    ProcInfo,
    /// `tkmContextInfo` (list: one row per context)
    ContextInfo,
    /// `tkmSysProcBuddyInfo` (list: one row per node and zone)
    SysProcBuddyInfo,
    /// `tkmSysProcWireless` (list: one row per interface)
    SysProcWireless,
    /// `tkmLogs` (one row per log entry of a `LogPackage`)
    Logs,
}

impl Table {
    /// Every table, in the order [`load_session`] reads them.
    pub const ALL: [Table; 12] = [
        Table::SysProcStat,
        Table::SysProcMemInfo,
        Table::SysProcPressure,
        Table::ProcEvent,
        Table::SysProcDiskStats,
        Table::SysProcVmStat,
        Table::SysProcBuddyInfo,
        Table::SysProcWireless,
        Table::ContextInfo,
        Table::ProcInfo,
        Table::ProcAcct,
        Table::Logs,
    ];

    /// SQL table name, e.g. `"tkmProcInfo"`.
    pub fn name(self) -> &'static str {
        match self {
            Table::ProcEvent => "tkmProcEvent",
            Table::SysProcStat => "tkmSysProcStat",
            Table::SysProcMemInfo => "tkmSysProcMemInfo",
            Table::SysProcDiskStats => "tkmSysProcDiskStats",
            Table::SysProcPressure => "tkmSysProcPressure",
            Table::SysProcVmStat => "tkmSysProcVMStat",
            Table::ProcAcct => "tkmProcAcct",
            Table::ProcInfo => "tkmProcInfo",
            Table::ContextInfo => "tkmContextInfo",
            Table::SysProcBuddyInfo => "tkmSysProcBuddyInfo",
            Table::SysProcWireless => "tkmSysProcWireless",
            Table::Logs => "tkmLogs",
        }
    }

    /// Data column names, in storage order (see [`cols`]).
    pub fn columns(self) -> &'static [&'static str] {
        match self {
            Table::ProcEvent => cols::PROC_EVENT,
            Table::SysProcStat => cols::SYS_PROC_STAT,
            Table::SysProcMemInfo => cols::SYS_PROC_MEM_INFO,
            Table::SysProcDiskStats => cols::SYS_PROC_DISK_STATS,
            Table::SysProcPressure => cols::SYS_PROC_PRESSURE,
            Table::SysProcVmStat => cols::SYS_PROC_VM_STAT,
            Table::ProcAcct => cols::PROC_ACCT,
            Table::ProcInfo => cols::PROC_INFO,
            Table::ContextInfo => cols::CONTEXT_INFO,
            Table::SysProcBuddyInfo => cols::SYS_PROC_BUDDY_INFO,
            Table::SysProcWireless => cols::SYS_PROC_WIRELESS,
            Table::Logs => cols::LOGS,
        }
    }

    /// Whether one sample of this table is stored as several rows, one per
    /// list element (cores, disks, processes, contexts, zones, interfaces).
    fn is_list(self) -> bool {
        matches!(
            self,
            Table::SysProcStat
                | Table::SysProcDiskStats
                | Table::ProcInfo
                | Table::ContextInfo
                | Table::SysProcBuddyInfo
                | Table::SysProcWireless
        )
    }

    /// `INSERT` statement for one row: time columns, data columns, `SessionId`.
    fn insert_sql(self) -> String {
        let c = self.columns();
        format!(
            "INSERT INTO {} (SystemTime,MonotonicTime,ReceiveTime,{},SessionId) VALUES ({})",
            self.name(),
            c.join(","),
            vec!["?"; c.len() + 4].join(",")
        )
    }
}

/// SQLite integer value; values beyond `i64` are stored as `i64::MAX`.
fn i(v: impl TryInto<i64>) -> Value {
    Value::Integer(v.try_into().unwrap_or(i64::MAX))
}
/// SQLite text value.
fn t(s: &str) -> Value {
    Value::Text(s.to_string())
}
/// SQLite real value.
fn r(v: f32) -> Value {
    Value::Real(v as f64)
}

/// Maps a payload to its table and data-column values.
///
/// # Arguments
/// * `p` - The payload to store.
///
/// # Returns
/// The table and one row of values per stored row, each in the order of
/// [`Table::columns`] (without the time columns and `SessionId`). The
/// all-CPU line of /proc/stat is stored as a row named `cpu` before the
/// per-core rows. A `LogPackage` gives one row per entry; its times are
/// added by [`stored_rows`].
pub fn rows_of(p: &Payload) -> (Table, Vec<Vec<Value>>) {
    match p {
        Payload::LogPackage(l) => (
            Table::Logs,
            l.entry
                .iter()
                .map(|e| {
                    vec![
                        t(&e.app_name), i(e.pid), i(e.cpid), t(&e.cid.to_string()), i(e.prio), t(&e.message),
                        i(e.system_time_usec), i(e.monotonic_time_usec),
                    ]
                })
                .collect(),
        ),
        Payload::ProcEvent(e) => (
            Table::ProcEvent,
            vec![vec![i(e.fork_count), i(e.exec_count), i(e.exit_count), i(e.uid_count), i(e.gid_count)]],
        ),
        Payload::SysProcStat(s) => {
            let cpu = |c: &monitor::CpuStat| vec![t(&c.name), i(c.all), i(c.usr), i(c.sys), i(c.iow)];
            let mut rows = Vec::new();
            if let Some(c) = &s.cpu {
                rows.push(cpu(c));
            }
            rows.extend(s.core.iter().map(cpu));
            (Table::SysProcStat, rows)
        }
        Payload::SysProcMemInfo(m) => (
            Table::SysProcMemInfo,
            vec![vec![
                i(m.mem_total), i(m.mem_free), i(m.mem_available), i(m.mem_cached),
                i(m.mem_percent), i(m.active), i(m.inactive), i(m.slab), i(m.kreclaimable),
                i(m.sreclaimable), i(m.sunreclaim), i(m.kernel_stack), i(m.swap_total),
                i(m.swap_free), i(m.swap_cached), i(m.swap_percent), i(m.cma_total), i(m.cma_free),
            ]],
        ),
        Payload::SysProcDiskStats(d) => (
            Table::SysProcDiskStats,
            d.disk
                .iter()
                .map(|e| {
                    vec![
                        i(e.node_major), i(e.node_minor), t(&e.name), i(e.reads_completed),
                        i(e.reads_merged), i(e.reads_spent_ms), i(e.writes_completed),
                        i(e.writes_merged), i(e.writes_spent_ms), i(e.io_in_progress),
                        i(e.io_spent_ms), i(e.io_weighted_ms),
                    ]
                })
                .collect(),
        ),
        Payload::SysProcPressure(p) => {
            let mut row = Vec::with_capacity(24);
            for psi in [&p.cpu_some, &p.cpu_full, &p.mem_some, &p.mem_full, &p.io_some, &p.io_full] {
                let d = (*psi).unwrap_or_default();
                row.extend([r(d.avg10), r(d.avg60), r(d.avg300), i(d.total)]);
            }
            (Table::SysProcPressure, vec![row])
        }
        Payload::SysProcVmStat(v) => (
            Table::SysProcVmStat,
            vec![vec![
                i(v.pgpgin), i(v.pgpgout), i(v.pswpin), i(v.pswpout), i(v.pgmajfault),
                i(v.pgreuse), i(v.pgsteal_kswapd), i(v.pgsteal_direct), i(v.pgsteal_khugepaged),
                i(v.pgsteal_anon), i(v.pgsteal_file), i(v.pgscan_kswapd), i(v.pgscan_direct),
                i(v.pgscan_khugepaged), i(v.pgscan_direct_throttle), i(v.pgscan_anon),
                i(v.pgscan_file), i(v.oom_kill), i(v.compact_stall), i(v.compact_fail),
                i(v.compact_success), i(v.thp_fault_alloc), i(v.thp_collapse_alloc),
                i(v.thp_collapse_alloc_failed), i(v.thp_file_alloc), i(v.thp_file_mapped),
                i(v.thp_split_page), i(v.thp_split_page_failed), i(v.thp_zero_page_alloc),
                i(v.thp_zero_page_alloc_failed), i(v.thp_swpout), i(v.thp_swpout_fallback),
            ]],
        ),
        Payload::ProcAcct(a) => {
            let cpu = a.cpu.unwrap_or_default();
            let mem = a.mem.unwrap_or_default();
            let ctx = a.ctx.unwrap_or_default();
            let swp = a.swp.unwrap_or_default();
            let io = a.io.unwrap_or_default();
            let rec = a.reclaim.unwrap_or_default();
            let thr = a.thrashing.unwrap_or_default();
            (
                Table::ProcAcct,
                vec![vec![
                    t(&a.ac_comm), i(a.ac_uid), i(a.ac_gid), i(a.ac_pid), i(a.ac_ppid),
                    i(a.ac_utime), i(a.ac_stime), i(cpu.cpu_count), i(cpu.cpu_run_real_total),
                    i(cpu.cpu_run_virtual_total), i(cpu.cpu_delay_total), i(cpu.cpu_delay_average),
                    i(mem.coremem), i(mem.virtmem), i(mem.hiwater_rss), i(mem.hiwater_vm),
                    i(ctx.nvcsw), i(ctx.nivcsw), i(swp.swapin_count), i(swp.swapin_delay_total),
                    i(swp.swapin_delay_average), i(io.blkio_count), i(io.blkio_delay_total),
                    i(io.blkio_delay_average), i(io.read_bytes), i(io.write_bytes),
                    i(io.read_char), i(io.write_char), i(io.read_syscalls), i(io.write_syscalls),
                    i(rec.freepages_count), i(rec.freepages_delay_total),
                    i(rec.freepages_delay_average), i(thr.thrashing_count),
                    i(thr.thrashing_delay_total), i(thr.thrashing_delay_average),
                ]],
            )
        }
        Payload::ProcInfo(p) => (
            Table::ProcInfo,
            p.entry
                .iter()
                .map(|e| {
                    vec![
                        t(&e.comm), i(e.pid), i(e.ppid), i(e.nstgid), t(&e.ctx_id.to_string()), t(&e.ctx_name),
                        i(e.cpu_time), i(e.cpu_percent), i(e.mem_rss), i(e.mem_pss), i(e.fd_count),
                    ]
                })
                .collect(),
        ),
        Payload::ContextInfo(c) => (
            Table::ContextInfo,
            c.entry
                .iter()
                .map(|e| {
                    vec![
                        t(&e.ctx_id.to_string()), t(&e.ctx_name), i(e.total_cpu_time),
                        i(e.total_cpu_percent), i(e.total_mem_rss), i(e.total_mem_pss),
                        i(e.total_fd_count),
                    ]
                })
                .collect(),
        ),
        Payload::SysProcBuddyInfo(b) => (
            Table::SysProcBuddyInfo,
            b.node.iter().map(|n| vec![t(&n.name), t(&n.zone), t(&n.data)]).collect(),
        ),
        Payload::SysProcWireless(w) => (
            Table::SysProcWireless,
            w.ifw
                .iter()
                .map(|f| {
                    vec![
                        t(&f.name), t(&f.status), i(f.quality_link), i(f.quality_level),
                        i(f.quality_noise), i(f.discarded_nwid), i(f.discarded_crypt),
                        i(f.discarded_frag), i(f.discarded_retry), i(f.discarded_misc),
                        i(f.missed_beacon),
                    ]
                })
                .collect(),
        ),
    }
}

/// Maps a sample to its table and rows: the three time columns, then the
/// data columns of [`rows_of`] (no `SessionId`).
///
/// Every row takes the sample's times, except log entries, which keep the
/// device times of the entry itself (`LogEntry.system_time_sec` and
/// `monotonic_time_sec`) and the sample's receive time.
pub fn stored_rows(s: &Sample) -> (Table, Vec<Vec<Value>>) {
    let (table, rows) = rows_of(&s.payload);
    let rows = match &s.payload {
        Payload::LogPackage(l) => rows
            .into_iter()
            .zip(&l.entry)
            .map(|(data, e)| with_times(e.system_time_sec, e.monotonic_time_sec, s.times.receive, data))
            .collect(),
        _ => rows
            .into_iter()
            .map(|data| with_times(s.times.system, s.times.monotonic, s.times.receive, data))
            .collect(),
    };
    (table, rows)
}

/// A row with the three time columns before the data columns.
fn with_times(system: u64, monotonic: u64, receive: u64, data: Vec<Value>) -> Vec<Value> {
    let mut vals = Vec::with_capacity(data.len() + 4);
    vals.extend([i(system), i(monotonic), i(receive)]);
    vals.extend(data);
    vals
}

// ---------------------------------------------------------------------------
// Recorder
// ---------------------------------------------------------------------------

/// Messages from a [`Recorder`] to its writer thread.
#[allow(clippy::large_enum_variant)]
enum StoreMsg {
    /// Start a session (ends the current one first).
    Begin {
        /// The device's `SessionInfo` (hash, core count).
        info: monitor::SessionInfo,
        /// Device the session belongs to.
        target: DeviceTarget,
        /// Start time, seconds since the epoch.
        started: u64,
    },
    /// Queue a sample for the current session.
    Sample(Arc<Sample>),
    /// End the current session.
    End {
        /// End time, seconds since the epoch.
        ended: u64,
    },
}

/// Counters the recorder thread updates for the status bar.
#[derive(Default)]
pub struct RecorderStats {
    /// Data rows written since the recorder was opened.
    pub rows: AtomicU64,
    /// Sessions started since the recorder was opened.
    pub sessions: AtomicU64,
    /// Last database error, if any.
    pub last_error: Mutex<Option<String>>,
}

/// Background database writer. Dropping it flushes and closes the session.
///
/// Calls only queue messages, so the UI and network threads never wait on
/// the disk or the network. Samples are written in one transaction per
/// flush ([`FLUSH_EVERY`] or [`FLUSH_ROWS`], whichever comes first).
pub struct Recorder {
    /// Queue to the writer thread; `None` once dropping.
    tx: Option<Sender<StoreMsg>>,
    /// The writer thread, joined on drop.
    join: Option<JoinHandle<()>>,
    /// Rows, sessions and errors, for display.
    pub stats: Arc<RecorderStats>,
    /// Database being written.
    pub target: DbTarget,
}

/// Longest time samples wait in memory before being written.
const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// Queued samples that trigger an early flush.
const FLUSH_ROWS: usize = 5000;

impl Recorder {
    /// Opens (or creates) a database and starts the writer thread.
    ///
    /// SQLite: missing parent folders are created and the tables are
    /// created if the file is new ([`open_rw`]). PostgreSQL: the writer
    /// thread connects and creates missing tables itself, so a slow or
    /// unreachable server never blocks the caller; connection errors show
    /// up in [`RecorderStats::last_error`], and the next session or flush
    /// connects again.
    ///
    /// # Arguments
    /// * `target` - Database to write.
    ///
    /// # Returns
    /// The recorder, with no session open yet.
    ///
    /// # Errors
    /// SQLite errors from opening the file or creating the tables.
    ///
    /// # Panics
    /// If the OS refuses to create a thread.
    pub fn open(target: &DbTarget) -> Result<Self> {
        let sink = match target {
            DbTarget::Sqlite(path) => {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                Sink::Lite(open_rw(path)?)
            }
            DbTarget::Postgres(cfg) => Sink::Pg { cfg: cfg.clone(), client: None, types: HashMap::new() },
        };
        let stats = Arc::new(RecorderStats::default());
        let (tx, rx) = mpsc::channel();
        let st = stats.clone();
        let join = std::thread::Builder::new()
            .name("tkm-recorder".into())
            .spawn(move || writer(sink, rx, st))
            .expect("spawn recorder");
        Ok(Self {
            tx: Some(tx),
            join: Some(join),
            stats,
            target: target.clone(),
        })
    }

    /// Starts recording a new session; an open session is ended first.
    ///
    /// Adds or updates the device row and inserts a session row with
    /// `EndTimestamp` 0. A session with the same hash is replaced, as
    /// TkmReader does.
    ///
    /// # Arguments
    /// * `info` - The device's `SessionInfo`.
    /// * `target` - Device the session belongs to.
    /// * `started` - Start time, seconds since the epoch.
    pub fn begin_session(&self, info: monitor::SessionInfo, target: DeviceTarget, started: u64) {
        self.send(StoreMsg::Begin { info, target, started });
    }

    /// Queues a sample for the open session; ignored when none is open.
    pub fn sample(&self, s: Arc<Sample>) {
        self.send(StoreMsg::Sample(s));
    }

    /// Flushes and ends the open session.
    ///
    /// # Arguments
    /// * `ended` - End time stored in `EndTimestamp`, seconds since the epoch.
    pub fn end_session(&self, ended: u64) {
        self.send(StoreMsg::End { ended });
    }

    /// Queues a message; a stopped writer drops it silently.
    fn send(&self, m: StoreMsg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(m);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Opens a database for writing and creates any missing tables.
///
/// Foreign keys are enabled (so deleting a session cascades) and a 5 s busy
/// timeout lets a reader and the recorder share the file.
///
/// # Arguments
/// * `path` - Database file; created if missing.
///
/// # Errors
/// SQLite errors from opening or from the `CREATE TABLE` statements.
pub fn open_rw(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    conn.execute_batch(CREATE_TABLES)?;
    for (table, column) in ADDED_COLUMNS {
        if !existing_columns(&conn, table)?.contains(*column) {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0;"))?;
        }
    }
    Ok(conn)
}

/// Integer columns added after TkmViewer 2.0.0-alpha.2 / TkmReader
/// 2.0.0-beta created their first tables, as (table, column). [`open_rw`]
/// adds a missing one to an existing table, old rows getting 0: `tkmLogs.CPID` (LibTaskMonitor v1.3.0),
/// `tkmProcInfo.CPID` (`nstgid`, v1.4.0), `tkmLogs.SystemTimeUsec` and
/// `tkmLogs.MonotonicTimeUsec` (v1.4.1).
pub(crate) const ADDED_COLUMNS: &[(&str, &str)] = &[
    ("tkmLogs", "CPID"),
    ("tkmProcInfo", "CPID"),
    ("tkmLogs", "SystemTimeUsec"),
    ("tkmLogs", "MonotonicTimeUsec"),
];

/// Every table of the schema, children before `tkmSessions` and `tkmDevices`.
fn all_table_names() -> Vec<&'static str> {
    let mut names: Vec<&str> = Table::ALL.iter().map(|t| t.name()).collect();
    names.extend(["tkmSessions", "tkmDevices"]);
    names
}

/// Reinitializes a database: drops every TkmReader table, data
/// and sessions included, and creates the current schema empty, in one
/// transaction.
///
/// SQLite: a missing file is created. PostgreSQL: the tables are dropped
/// with `CASCADE`, so foreign keys from other tables do not block it.
///
/// # Arguments
/// * `db` - SQLite file or PostgreSQL server.
///
/// # Errors
/// Database errors; nothing is dropped then.
pub fn reinit(db: &DbTarget) -> Result<()> {
    match db {
        DbTarget::Sqlite(path) => {
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(dir);
            }
            let mut conn = Connection::open(path)?;
            conn.busy_timeout(Duration::from_secs(5))?;
            let tx = conn.transaction()?;
            let drop: String = all_table_names().iter().map(|n| format!("DROP TABLE IF EXISTS {n};")).collect();
            tx.execute_batch(&drop)?;
            tx.execute_batch(CREATE_TABLES)?;
            tx.commit()?;
            Ok(())
        }
        DbTarget::Postgres(cfg) => {
            let drop: String = all_table_names().iter().map(|n| format!("DROP TABLE IF EXISTS {n} CASCADE;")).collect();
            pg::reinit(cfg, &drop)
        }
    }
}

/// The recorder's connection. One lives per recorder, so the size gap
/// between the variants does not matter.
#[allow(clippy::large_enum_variant)]
enum Sink {
    /// SQLite file.
    Lite(Connection),
    /// PostgreSQL server, connected on first use and again after a drop.
    Pg {
        /// Server.
        cfg: PgConfig,
        /// Open connection, if any.
        client: Option<postgres::Client>,
        /// Column types per table, read from the server once.
        types: HashMap<&'static str, Vec<postgres::types::Type>>,
    },
}

impl Sink {
    /// The PostgreSQL connection, opened (and the tables created) if there
    /// is none or it dropped.
    ///
    /// # Panics
    /// On an SQLite sink.
    fn pg(&mut self) -> Result<&mut postgres::Client> {
        let Sink::Pg { cfg, client, types } = self else { unreachable!("not a PostgreSQL sink") };
        if client.as_ref().is_none_or(|c| c.is_closed()) {
            *client = None;
            types.clear();
            *client = Some(pg::open_rw(cfg)?);
        }
        Ok(client.as_mut().unwrap())
    }

    /// Writes full rows per table to PostgreSQL ([`pg::write_rows`]),
    /// connecting first if needed.
    ///
    /// # Returns
    /// Number of rows written.
    fn pg_write(&mut self, batch: &[(Table, Vec<Vec<Value>>)]) -> Result<u64> {
        self.pg()?;
        let Sink::Pg { client: Some(c), types, .. } = self else { unreachable!("connected above") };
        pg::write_rows(c, types, batch)
    }
}

/// State of the recorder thread.
struct Writer {
    /// The database.
    sink: Sink,
    /// Row id of the open session in `tkmSessions`.
    session_id: Option<i64>,
    /// Samples not yet written.
    pending: Vec<Arc<Sample>>,
    /// Shared counters.
    stats: Arc<RecorderStats>,
}

/// Recorder thread body: applies messages and flushes on time or size.
///
/// When the [`Recorder`] is dropped the channel closes; the thread then
/// flushes, ends the open session with the current time and exits.
fn writer(sink: Sink, rx: Receiver<StoreMsg>, stats: Arc<RecorderStats>) {
    let mut w = Writer {
        sink,
        session_id: None,
        pending: Vec::new(),
        stats,
    };
    let mut last_flush = Instant::now();
    loop {
        match rx.recv_timeout(FLUSH_EVERY) {
            Ok(StoreMsg::Sample(s)) => {
                if w.session_id.is_some() {
                    w.pending.push(s);
                }
            }
            Ok(StoreMsg::Begin { info, target, started }) => {
                w.flush();
                w.end(started);
                let res = w.begin(&info, &target, started);
                w.report(res);
            }
            Ok(StoreMsg::End { ended }) => {
                w.flush();
                w.end(ended);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                w.flush();
                w.end(crate::sample::now_secs());
                return;
            }
        }
        if w.pending.len() >= FLUSH_ROWS || last_flush.elapsed() >= FLUSH_EVERY {
            w.flush();
            last_flush = Instant::now();
        }
    }
}

impl Writer {
    /// Logs an error and keeps it in [`RecorderStats::last_error`].
    fn report<T>(&self, r: Result<T>) {
        if let Err(e) = r {
            log::error!("recorder: {e}");
            *self.stats.last_error.lock().unwrap() = Some(e.to_string());
        }
    }

    /// Inserts the device (if new) and the session rows in one transaction.
    ///
    /// # Errors
    /// Database errors; the session stays closed.
    fn begin(&mut self, info: &monitor::SessionInfo, target: &DeviceTarget, started: u64) -> Result<()> {
        let dev_hash = device_hash(&target.address, target.port);
        let name = session_name(target, started);
        let conn = match &mut self.sink {
            Sink::Lite(c) => c,
            sink @ Sink::Pg { .. } => {
                let id = pg::begin_session(
                    sink.pg()?,
                    [t(&dev_hash), t(&target.name), t(&target.address), i(target.port)],
                    [t(&info.hash), t(&name), i(info.core_count), i(started)],
                )?;
                self.session_id = Some(id);
                self.stats.sessions.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
        };
        let tx = conn.transaction()?;
        let dev_id: i64 = match tx
            .query_row("SELECT Id FROM tkmDevices WHERE Hash IS ?1 LIMIT 1", [&dev_hash], |r| r.get(0))
            .optional()?
        {
            Some(id) => {
                tx.execute("UPDATE tkmDevices SET Name = ?1 WHERE Id = ?2", params![target.name, id])?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO tkmDevices (Hash,Name,Address,Port) VALUES (?1,?2,?3,?4)",
                    params![dev_hash, target.name, target.address, target.port],
                )?;
                tx.last_insert_rowid()
            }
        };
        // A re-issued hash replaces the old session, as TkmReader does.
        tx.execute("DELETE FROM tkmSessions WHERE Hash IS ?1", [&info.hash])?;
        tx.execute(
            "INSERT INTO tkmSessions (Hash,Name,CoreCount,StartTimestamp,EndTimestamp,Device) VALUES (?1,?2,?3,?4,0,?5)",
            params![info.hash, name, info.core_count, started as i64, dev_id],
        )?;
        self.session_id = Some(tx.last_insert_rowid());
        tx.commit()?;
        self.stats.sessions.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Sets `EndTimestamp` of the open session and closes it.
    fn end(&mut self, ended: u64) {
        if let Some(id) = self.session_id.take() {
            let r = match &mut self.sink {
                Sink::Lite(c) => c
                    .execute("UPDATE tkmSessions SET EndTimestamp = ?1 WHERE Id = ?2", params![ended as i64, id])
                    .map(|_| ())
                    .map_err(Error::from),
                sink => sink.pg().and_then(|c| pg::end_session(c, id, ended as i64)),
            };
            self.report(r);
        }
    }

    /// Writes all pending samples in one transaction.
    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let Some(sid) = self.session_id else {
            self.pending.clear();
            return;
        };
        let batch = std::mem::take(&mut self.pending);
        let res = match &mut self.sink {
            Sink::Lite(conn) => (|| -> Result<u64> {
                let tx = conn.transaction()?;
                let mut n = 0u64;
                for s in &batch {
                    n += insert_sample(&tx, sid, s)?;
                }
                tx.commit()?;
                Ok(n)
            })(),
            sink => {
                // Full rows per table, tables in the order first seen.
                let mut by_table: Vec<(Table, Vec<Vec<Value>>)> = Vec::new();
                for s in &batch {
                    let (table, rows) = stored_rows(s);
                    let k = match by_table.iter().position(|(t, _)| *t == table) {
                        Some(k) => k,
                        None => {
                            by_table.push((table, Vec::new()));
                            by_table.len() - 1
                        }
                    };
                    by_table[k].1.extend(rows.into_iter().map(|row| full_row(row, sid)));
                }
                sink.pg_write(&by_table)
            }
        };
        match res {
            Ok(n) => {
                self.stats.rows.fetch_add(n, Ordering::Relaxed);
            }
            Err(e) => self.report::<()>(Err(e)),
        }
    }
}

/// Session name as TkmReader forms it: `<device name>.<YYYYmmdd-HHMMSS>`.
///
/// # Arguments
/// * `target` - Device, for its name.
/// * `started` - Start time, seconds since the epoch (formatted in local time).
///
/// # Returns
/// For example `board.20261205-151438`.
pub fn session_name(target: &DeviceTarget, started: u64) -> String {
    let ts = chrono::DateTime::from_timestamp(started as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y%m%d-%H%M%S").to_string())
        .unwrap_or_else(|| started.to_string());
    format!("{}.{}", target.name, ts)
}

/// Inserts one sample.
///
/// # Arguments
/// * `conn` - Open database (usually inside a transaction).
/// * `session_id` - Row id of the session in `tkmSessions`.
/// * `s` - The sample.
///
/// # Returns
/// Number of rows written (one per list entry for list payloads).
///
/// # Errors
/// SQLite errors from preparing or executing the insert.
pub fn insert_sample(conn: &Connection, session_id: i64, s: &Sample) -> rusqlite::Result<u64> {
    let (table, rows) = stored_rows(s);
    let mut stmt = conn.prepare_cached(&table.insert_sql())?;
    let n = rows.len() as u64;
    for row in rows {
        stmt.execute(params_from_iter(full_row(row, session_id)))?;
    }
    Ok(n)
}

/// A stored row in table column order: a row of [`stored_rows`] (the three
/// times and the data values), then `SessionId`.
fn full_row(mut row: Vec<Value>, session_id: i64) -> Vec<Value> {
    row.push(Value::Integer(session_id));
    row
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

/// One recorded session, joined with its device.
#[derive(Debug, Clone)]
pub struct SessionRow {
    /// `tkmSessions.Id`.
    pub id: i64,
    /// Session hash the device issued.
    pub hash: String,
    /// Session name (see [`session_name`]).
    pub name: String,
    /// CPU cores of the device.
    pub core_count: u32,
    /// Start time, seconds since the epoch.
    pub start: u64,
    /// End time, seconds since the epoch; 0 while recording or if the
    /// recorder stopped without ending it.
    pub end: u64,
    /// Device name (empty if the device row is missing).
    pub device_name: String,
    /// Device address.
    pub device_address: String,
    /// Device TCP port.
    pub device_port: i64,
}

impl SessionRow {
    /// Builds a row from the columns of [`LIST_SESSIONS_SQL`]; missing or
    /// unreadable values read as 0 or "".
    fn from_values(v: &[Value]) -> Self {
        let v = RowVals { vals: v, base: 0 };
        SessionRow {
            id: v.u(0) as i64,
            hash: v.s(1),
            name: v.s(2),
            core_count: v.u32(3),
            start: v.u(4),
            end: v.u(5),
            device_name: v.s(6),
            device_address: v.s(7),
            device_port: v.u(8) as i64,
        }
    }
}

/// Sessions joined with their devices, newest first; read by
/// [`SessionRow::from_values`]. Valid in SQLite and PostgreSQL.
const LIST_SESSIONS_SQL: &str = "SELECT s.Id, s.Hash, s.Name, s.CoreCount, s.StartTimestamp, s.EndTimestamp, \
     COALESCE(d.Name,''), COALESCE(d.Address,''), COALESCE(d.Port,0) \
     FROM tkmSessions s LEFT JOIN tkmDevices d ON d.Id = s.Device ORDER BY s.Id DESC";

/// Opens a database read-only, with a 5 s busy timeout.
///
/// # Errors
/// SQLite errors, e.g. when the file doesn't exist.
pub fn open_ro(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

/// All columns of an SQLite result row as [`Value`]s.
fn sqlite_values(row: &rusqlite::Row, n: usize) -> rusqlite::Result<Vec<Value>> {
    (0..n).map(|k| row.get::<_, Value>(k)).collect()
}

/// Lists the sessions of a database, newest first.
///
/// # Arguments
/// * `db` - SQLite file or PostgreSQL server.
///
/// # Errors
/// Database errors, e.g. a missing file, an unreachable server or a
/// database without the schema.
pub fn list_sessions(db: &DbTarget) -> Result<Vec<SessionRow>> {
    let path = match db {
        DbTarget::Sqlite(p) => p,
        DbTarget::Postgres(cfg) => return pg::list_sessions(cfg),
    };
    let conn = open_ro(path)?;
    let mut stmt = conn.prepare(LIST_SESSIONS_SQL)?;
    let rows = stmt
        .query_map([], |r| sqlite_values(r, 9).map(|v| SessionRow::from_values(&v)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Deletes a session and all its samples, in one transaction.
///
/// # Arguments
/// * `db` - SQLite file or PostgreSQL server.
/// * `session_id` - `tkmSessions.Id` of the session.
///
/// # Errors
/// Database errors; nothing is deleted then.
pub fn delete_session(db: &DbTarget, session_id: i64) -> Result<()> {
    let path = match db {
        DbTarget::Sqlite(p) => p,
        DbTarget::Postgres(cfg) => return pg::delete_session(cfg, session_id),
    };
    let conn = open_rw(path)?;
    let tx = conn.unchecked_transaction()?;
    for t in Table::ALL {
        tx.execute(&format!("DELETE FROM {} WHERE SessionId = ?1", t.name()), [session_id])?;
    }
    tx.execute("DELETE FROM tkmSessions WHERE Id = ?1", [session_id])?;
    tx.commit()?;
    Ok(())
}

/// Rows of a read-only query ([`query_readonly`]).
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    /// Column names as the database reports them (PostgreSQL folds
    /// unquoted names to lower case).
    pub columns: Vec<String>,
    /// The rows, at most the `max_rows` asked for.
    pub rows: Vec<Vec<Value>>,
    /// True when the query returned more rows than were kept.
    pub truncated: bool,
}

/// Longest a read-only query may run before it is interrupted.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs one SQL statement that cannot change the database, for the
/// Assistant's tools.
///
/// The database enforces read-only, not a parser: SQLite opens the file
/// read-only, sets `PRAGMA query_only` and refuses statements that
/// `sqlite3_stmt_readonly` says would write; PostgreSQL runs the statement in
/// a `READ ONLY` transaction with a `statement_timeout`. A statement that
/// runs longer than [`QUERY_TIMEOUT`] is interrupted.
///
/// # Arguments
/// * `db` - SQLite file or PostgreSQL server.
/// * `sql` - One statement (`SELECT`, `WITH`, `PRAGMA table_info`, ...).
/// * `max_rows` - Rows kept; the rest only set [`QueryResult::truncated`].
///
/// # Errors
/// Syntax errors, more than one statement, a statement that would write,
/// a timeout, or connection errors.
pub fn query_readonly(db: &DbTarget, sql: &str, max_rows: usize) -> Result<QueryResult> {
    let path = match db {
        DbTarget::Sqlite(p) => p,
        DbTarget::Postgres(cfg) => return pg::query_readonly(cfg, sql, max_rows),
    };
    let conn = open_ro(path)?;
    conn.execute_batch("PRAGMA query_only = ON")?;
    let mut stmt = conn.prepare(sql.trim().trim_end_matches(';'))?;
    if !stmt.readonly() {
        return Err(Error::Other("only statements that read are allowed".into()));
    }
    let columns: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let n = columns.len();
    // Interrupt a runaway query from a timer thread.
    let interrupt = conn.get_interrupt_handle();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if let Err(RecvTimeoutError::Timeout) = done_rx.recv_timeout(QUERY_TIMEOUT) {
            interrupt.interrupt();
        }
    });
    let mut out = QueryResult { columns, ..Default::default() };
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if out.rows.len() >= max_rows {
            out.truncated = true;
            break;
        }
        out.rows.push(sqlite_values(r, n)?);
    }
    let _ = done_tx.send(());
    Ok(out)
}

/// Names of the columns a table has, empty if the table is missing.
fn existing_columns(conn: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// Reads every sample of one session, table by table.
///
/// Rows of list tables that share the same timestamps are regrouped into one
/// snapshot sample; a repeated entry also starts a new snapshot, so two
/// snapshots taken in the same second stay separate. Columns missing in
/// older databases read as 0 or "".
///
/// # Arguments
/// * `db` - SQLite file or PostgreSQL server.
/// * `session_id` - `tkmSessions.Id` of the session.
/// * `f` - Called with each sample, in row order within each table.
/// * `progress` - Called with each table before it is read.
///
/// # Errors
/// Database errors from opening or querying.
pub fn load_session(
    db: &DbTarget,
    session_id: i64,
    mut f: impl FnMut(Sample),
    mut progress: impl FnMut(Table),
) -> Result<()> {
    let path = match db {
        DbTarget::Sqlite(p) => p,
        DbTarget::Postgres(cfg) => {
            let mut g = Grouper::default();
            return pg::load_session(
                cfg,
                session_id,
                |table, vals| match vals {
                    Some(v) => g.push(table, &v, &mut f),
                    None => g.finish(&mut f),
                },
                &mut progress,
            );
        }
    };
    let conn = open_ro(path)?;
    let mut g = Grouper::default();
    for table in Table::ALL {
        progress(table);
        let have = existing_columns(&conn, table.name())?;
        if have.is_empty() {
            continue;
        }
        let select: Vec<String> = table
            .columns()
            .iter()
            .map(|c| if have.contains(*c) { format!("\"{c}\"") } else { "NULL".into() })
            .collect();
        let sql = format!(
            "SELECT SystemTime, MonotonicTime, ReceiveTime, {} FROM {} WHERE SessionId = ?1 ORDER BY Id",
            select.join(","),
            table.name()
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([session_id])?;
        let n = table.columns().len() + 3;
        while let Some(row) = rows.next()? {
            g.push(table, &sqlite_values(row, n)?, &mut f);
        }
        g.finish(&mut f);
    }
    Ok(())
}

/// Turns stored rows of one table back into samples.
///
/// Single-row tables give one sample per row. List tables collect rows into
/// one snapshot until the timestamps change or an entry repeats.
#[derive(Default)]
struct Grouper {
    /// Snapshot being collected: its times and payload.
    group: Option<(Times, Payload)>,
    /// Entries already in the snapshot.
    keys: HashSet<String>,
}

impl Grouper {
    /// Adds one stored row: three time columns, then the table's data
    /// columns.
    fn push(&mut self, table: Table, vals: &[Value], f: &mut impl FnMut(Sample)) {
        let t = RowVals { vals, base: 0 };
        let times = Times { system: t.u(0), monotonic: t.u(1), receive: t.u(2) };
        let v = RowVals { vals, base: 3 };
        if table == Table::Logs {
            // One package per stored entry; the entry keeps its own times.
            let entry = logger::LogEntry {
                app_name: v.s(0),
                pid: v.u32(1),
                cpid: v.u32(2),
                cid: v.u(3),
                prio: v.i32(4),
                message: v.s(5),
                system_time_sec: times.system,
                system_time_usec: v.u32(6),
                monotonic_time_sec: times.monotonic,
                monotonic_time_usec: v.u32(7),
            };
            f(Sample { times, payload: Payload::LogPackage(logger::LogPackage { entry: vec![entry] }) });
            return;
        }
        if !table.is_list() {
            f(Sample { times, payload: single_row(table, &v) });
            return;
        }
        // A new snapshot starts when the timestamps change, or when an
        // entry repeats (two snapshots taken within the same second).
        let key = match table {
            Table::SysProcStat | Table::SysProcWireless => v.s(0),
            _ => v.s(0) + "/" + &v.s(1),
        };
        if let Some((gt, _)) = &self.group
            && (*gt != times || self.keys.contains(&key))
        {
            self.finish(f);
        }
        self.keys.insert(key);
        let (_, p) = self.group.get_or_insert_with(|| (times, empty_list(table)));
        push_list_row(p, &v);
    }

    /// Emits the snapshot being collected, if any.
    fn finish(&mut self, f: &mut impl FnMut(Sample)) {
        if let Some((times, payload)) = self.group.take() {
            f(Sample { times, payload });
        }
        self.keys.clear();
    }
}

/// Data columns of a stored row, read leniently.
///
/// Old or hand-made databases may hold NULL, text or real values where the
/// schema says integer; the readers below convert what they can and read
/// anything else as zero or empty.
struct RowVals<'a> {
    /// The row's values.
    vals: &'a [Value],
    /// Index of the first data column (after the time columns).
    base: usize,
}

impl RowVals<'_> {
    /// Column `k` (after `base`), NULL when out of range.
    fn get(&self, k: usize) -> &Value {
        self.vals.get(self.base + k).unwrap_or(&Value::Null)
    }
    /// Data column `k` as `u64`.
    fn u(&self, k: usize) -> u64 {
        match self.get(k) {
            Value::Integer(v) => *v as u64,
            Value::Real(v) => *v as u64,
            Value::Text(s) => s.parse().unwrap_or(0),
            _ => 0,
        }
    }
    /// Data column `k` as `u32` (truncating).
    fn u32(&self, k: usize) -> u32 {
        self.u(k) as u32
    }
    /// Data column `k` as `i32`.
    fn i32(&self, k: usize) -> i32 {
        match self.get(k) {
            Value::Integer(v) => *v as i32,
            Value::Real(v) => *v as i32,
            _ => 0,
        }
    }
    /// Data column `k` as `f32`.
    fn f(&self, k: usize) -> f32 {
        match self.get(k) {
            Value::Integer(v) => *v as f32,
            Value::Real(v) => *v as f32,
            _ => 0.0,
        }
    }
    /// Data column `k` as text (integers are formatted).
    fn s(&self, k: usize) -> String {
        match self.get(k) {
            Value::Text(s) => s.clone(),
            Value::Integer(v) => v.to_string(),
            _ => String::new(),
        }
    }
}

/// An empty list payload for a list table.
///
/// # Panics
/// If `t` is not a list table.
fn empty_list(t: Table) -> Payload {
    match t {
        Table::SysProcStat => Payload::SysProcStat(Default::default()),
        Table::SysProcDiskStats => Payload::SysProcDiskStats(Default::default()),
        Table::ProcInfo => Payload::ProcInfo(Default::default()),
        Table::ContextInfo => Payload::ContextInfo(Default::default()),
        Table::SysProcBuddyInfo => Payload::SysProcBuddyInfo(Default::default()),
        Table::SysProcWireless => Payload::SysProcWireless(Default::default()),
        _ => unreachable!("not a list table"),
    }
}

/// Appends one stored row to a list payload.
fn push_list_row(p: &mut Payload, v: &RowVals) {
    match p {
        Payload::SysProcStat(s) => {
            let c = monitor::CpuStat {
                name: v.s(0),
                all: v.u32(1),
                usr: v.u32(2),
                sys: v.u32(3),
                iow: v.u32(4),
            };
            if c.name == "cpu" && s.cpu.is_none() {
                s.cpu = Some(c);
            } else {
                s.core.push(c);
            }
        }
        Payload::SysProcDiskStats(d) => d.disk.push(monitor::DiskStatEntry {
            node_major: v.u32(0),
            node_minor: v.u32(1),
            name: v.s(2),
            reads_completed: v.u(3),
            reads_merged: v.u(4),
            reads_spent_ms: v.u(5),
            writes_completed: v.u(6),
            writes_merged: v.u(7),
            writes_spent_ms: v.u(8),
            io_in_progress: v.u(9),
            io_spent_ms: v.u(10),
            io_weighted_ms: v.u(11),
        }),
        Payload::ProcInfo(p) => p.entry.push(monitor::ProcInfoEntry {
            comm: v.s(0),
            pid: v.u32(1),
            ppid: v.u32(2),
            nstgid: v.u32(3),
            ctx_id: v.u(4),
            ctx_name: v.s(5),
            cpu_time: v.u(6),
            cpu_percent: v.u32(7),
            mem_rss: v.u(8),
            mem_pss: v.u(9),
            fd_count: v.u32(10),
        }),
        Payload::ContextInfo(c) => c.entry.push(monitor::ContextInfoEntry {
            ctx_id: v.u(0),
            ctx_name: v.s(1),
            total_cpu_time: v.u(2),
            total_cpu_percent: v.u32(3),
            total_mem_rss: v.u(4),
            total_mem_pss: v.u(5),
            total_fd_count: v.u32(6),
        }),
        Payload::SysProcBuddyInfo(b) => b.node.push(monitor::BuddyInfo {
            name: v.s(0),
            zone: v.s(1),
            data: v.s(2),
        }),
        Payload::SysProcWireless(w) => w.ifw.push(monitor::WlanInterface {
            name: v.s(0),
            status: v.s(1),
            quality_link: v.i32(2),
            quality_level: v.i32(3),
            quality_noise: v.i32(4),
            discarded_nwid: v.u32(5),
            discarded_crypt: v.u32(6),
            discarded_frag: v.u32(7),
            discarded_retry: v.u32(8),
            discarded_misc: v.u32(9),
            missed_beacon: v.u32(10),
        }),
        _ => {}
    }
}

/// Builds the payload of a single-row table from one stored row.
///
/// # Panics
/// If `t` is a list table.
fn single_row(t: Table, v: &RowVals) -> Payload {
    match t {
        Table::ProcEvent => Payload::ProcEvent(monitor::ProcEvent {
            fork_count: v.u32(0),
            exec_count: v.u32(1),
            exit_count: v.u32(2),
            uid_count: v.u32(3),
            gid_count: v.u32(4),
        }),
        Table::SysProcMemInfo => Payload::SysProcMemInfo(monitor::SysProcMemInfo {
            mem_total: v.u(0),
            mem_free: v.u(1),
            mem_available: v.u(2),
            mem_cached: v.u(3),
            mem_percent: v.u32(4),
            active: v.u(5),
            inactive: v.u(6),
            slab: v.u(7),
            kreclaimable: v.u(8),
            sreclaimable: v.u(9),
            sunreclaim: v.u(10),
            kernel_stack: v.u(11),
            swap_total: v.u(12),
            swap_free: v.u(13),
            swap_cached: v.u(14),
            swap_percent: v.u32(15),
            cma_total: v.u(16),
            cma_free: v.u(17),
        }),
        Table::SysProcPressure => {
            let psi = |k: usize| -> Option<monitor::PsiData> {
                Some(monitor::PsiData {
                    avg10: v.f(k),
                    avg60: v.f(k + 1),
                    avg300: v.f(k + 2),
                    total: v.u(k + 3),
                })
            };
            Payload::SysProcPressure(monitor::SysProcPressure {
                cpu_some: psi(0),
                cpu_full: psi(4),
                mem_some: psi(8),
                mem_full: psi(12),
                io_some: psi(16),
                io_full: psi(20),
            })
        }
        Table::SysProcVmStat => {
            let mut a = [0u64; 32];
            for (k, slot) in a.iter_mut().enumerate() {
                *slot = v.u(k);
            }
            Payload::SysProcVmStat(monitor::SysProcVmStat {
                pgpgin: a[0],
                pgpgout: a[1],
                pswpin: a[2],
                pswpout: a[3],
                pgmajfault: a[4],
                pgreuse: a[5],
                pgsteal_kswapd: a[6],
                pgsteal_direct: a[7],
                pgsteal_khugepaged: a[8],
                pgsteal_anon: a[9],
                pgsteal_file: a[10],
                pgscan_kswapd: a[11],
                pgscan_direct: a[12],
                pgscan_khugepaged: a[13],
                pgscan_direct_throttle: a[14],
                pgscan_anon: a[15],
                pgscan_file: a[16],
                oom_kill: a[17],
                compact_stall: a[18],
                compact_fail: a[19],
                compact_success: a[20],
                thp_fault_alloc: a[21],
                thp_collapse_alloc: a[22],
                thp_collapse_alloc_failed: a[23],
                thp_file_alloc: a[24],
                thp_file_mapped: a[25],
                thp_split_page: a[26],
                thp_split_page_failed: a[27],
                thp_zero_page_alloc: a[28],
                thp_zero_page_alloc_failed: a[29],
                thp_swpout: a[30],
                thp_swpout_fallback: a[31],
            })
        }
        Table::ProcAcct => Payload::ProcAcct(monitor::ProcAcct {
            ac_comm: v.s(0),
            ac_uid: v.u32(1),
            ac_gid: v.u32(2),
            ac_pid: v.u32(3),
            ac_ppid: v.u32(4),
            ac_utime: v.u(5),
            ac_stime: v.u(6),
            cpu: Some(monitor::ProcAcctCpu {
                cpu_count: v.u(7),
                cpu_run_real_total: v.u(8),
                cpu_run_virtual_total: v.u(9),
                cpu_delay_total: v.u(10),
                cpu_delay_average: v.u(11),
            }),
            mem: Some(monitor::ProcAcctMem {
                coremem: v.u(12),
                virtmem: v.u(13),
                hiwater_rss: v.u(14),
                hiwater_vm: v.u(15),
            }),
            ctx: Some(monitor::ProcAcctCtx {
                nvcsw: v.u(16),
                nivcsw: v.u(17),
            }),
            swp: Some(monitor::ProcAcctSwp {
                swapin_count: v.u(18),
                swapin_delay_total: v.u(19),
                swapin_delay_average: v.u(20),
            }),
            io: Some(monitor::ProcAcctIo {
                blkio_count: v.u(21),
                blkio_delay_total: v.u(22),
                blkio_delay_average: v.u(23),
                read_bytes: v.u(24),
                write_bytes: v.u(25),
                read_char: v.u(26),
                write_char: v.u(27),
                read_syscalls: v.u(28),
                write_syscalls: v.u(29),
            }),
            reclaim: Some(monitor::ProcAcctReclaim {
                freepages_count: v.u(30),
                freepages_delay_total: v.u(31),
                freepages_delay_average: v.u(32),
            }),
            thrashing: Some(monitor::ProcAcctThrashing {
                thrashing_count: v.u(33),
                thrashing_delay_total: v.u(34),
                thrashing_delay_average: v.u(35),
            }),
        }),
        _ => unreachable!("list table"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tkmviewer-test-{}-{name}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn same_second_snapshots_stay_separate() {
        let path = tmp("same-second");
        let conn = open_rw(&path).unwrap();
        conn.execute("INSERT INTO tkmDevices (Hash,Name,Address,Port) VALUES ('d','d','a',1)", []).unwrap();
        conn.execute("INSERT INTO tkmSessions (Hash,Name,CoreCount,StartTimestamp,EndTimestamp,Device) VALUES ('s','s',1,0,0,1)", []).unwrap();
        let times = Times { system: 5, monotonic: 5, receive: 5 };
        for all in [10, 20] {
            let st = monitor::SysProcStat {
                cpu: Some(monitor::CpuStat { name: "cpu".into(), all, ..Default::default() }),
                core: vec![monitor::CpuStat { name: "cpu0".into(), all, ..Default::default() }],
            };
            insert_sample(&conn, 1, &Sample { times, payload: Payload::SysProcStat(st) }).unwrap();
        }
        let mut got = vec![];
        load_session(&DbTarget::Sqlite(path.clone()), 1, |s| got.push(s), |_| {}).unwrap();
        assert_eq!(got.len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn insert_sql_matches_column_count() {
        for t in Table::ALL {
            let sql = t.insert_sql();
            let q = sql.matches('?').count();
            assert_eq!(q, t.columns().len() + 4, "{}", t.name());
        }
    }

    /// Records a session with a list and a single-row payload, reads it
    /// back, then deletes it.
    fn round_trip(db: DbTarget, hash: &str) {
        let stats = {
            let rec = Recorder::open(&db).unwrap();
            let info = monitor::SessionInfo {
                hash: hash.into(),
                core_count: 2,
                ..Default::default()
            };
            rec.begin_session(info, DeviceTarget::default(), 1000);
            let times = Times { system: 10, monotonic: 20, receive: 30 };
            rec.sample(Arc::new(Sample {
                times,
                payload: Payload::ProcInfo(monitor::ProcInfo {
                    entry: vec![
                        monitor::ProcInfoEntry { comm: "it's".into(), pid: 1, nstgid: 3, ctx_id: u64::MAX, ..Default::default() },
                        monitor::ProcInfoEntry { comm: "b".into(), pid: 2, ..Default::default() },
                    ],
                }),
            }));
            rec.sample(Arc::new(Sample {
                times,
                payload: Payload::SysProcStat(monitor::SysProcStat {
                    cpu: Some(monitor::CpuStat { name: "cpu".into(), all: 50, ..Default::default() }),
                    core: vec![monitor::CpuStat { name: "cpu0".into(), all: 40, ..Default::default() }],
                }),
            }));
            rec.sample(Arc::new(Sample {
                times,
                payload: Payload::SysProcPressure(monitor::SysProcPressure {
                    io_full: Some(monitor::PsiData { avg10: 1.5, total: 7, ..Default::default() }),
                    ..Default::default()
                }),
            }));
            rec.sample(Arc::new(Sample {
                times,
                payload: Payload::SysProcDiskStats(monitor::SysProcDiskStats {
                    disk: vec![monitor::DiskStatEntry { node_major: 8, node_minor: 1, name: "sda1".into(), reads_completed: u64::MAX, ..Default::default() }],
                }),
            }));
            rec.end_session(2000);
            rec.stats.clone()
        };
        assert_eq!(*stats.last_error.lock().unwrap(), None);
        assert_eq!(stats.rows.load(Ordering::Relaxed), 6);
        let sessions: Vec<_> = list_sessions(&db).unwrap().into_iter().filter(|s| s.hash == hash).collect();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].end, 2000);
        assert_eq!(sessions[0].core_count, 2);
        let mut got = vec![];
        load_session(&db, sessions[0].id, |s| got.push(s), |_| {}).unwrap();
        assert_eq!(got.len(), 4);
        let pi = got.iter().find_map(|s| match &s.payload {
            Payload::ProcInfo(p) => Some(p.clone()),
            _ => None,
        });
        let pi = pi.unwrap();
        assert_eq!(pi.entry.len(), 2);
        assert_eq!(pi.entry[0].comm, "it's");
        assert_eq!(pi.entry[0].ctx_id, u64::MAX);
        assert_eq!(pi.entry[0].nstgid, 3);
        assert_eq!(got[0].times, Times { system: 10, monotonic: 20, receive: 30 });
        let psi = got.iter().find_map(|s| match &s.payload {
            Payload::SysProcPressure(p) => p.io_full,
            _ => None,
        });
        assert_eq!(psi.map(|p| (p.avg10, p.total)), Some((1.5, 7)));
        let disk = got.iter().find_map(|s| match &s.payload {
            Payload::SysProcDiskStats(d) => d.disk.first().cloned(),
            _ => None,
        });
        assert_eq!(disk.map(|d| (d.node_major, d.name, d.reads_completed)), Some((8, "sda1".to_string(), i64::MAX as u64)));
        delete_session(&db, sessions[0].id).unwrap();
        assert!(list_sessions(&db).unwrap().iter().all(|s| s.hash != hash));
    }

    #[test]
    fn record_and_read_back() {
        let path = tmp("rw");
        round_trip(DbTarget::Sqlite(path.clone()), "12345");
        let _ = std::fs::remove_file(&path);
    }

    /// Same round trip, then the logs and reinit check, against a
    /// PostgreSQL server, when
    /// `TKMVIEWER_TEST_PG` holds its URL (`postgresql://user@host/db`, the
    /// password from `PGPASSWORD`); skipped otherwise.
    #[test]
    fn record_and_read_back_postgres() {
        let Ok(url) = std::env::var("TKMVIEWER_TEST_PG") else {
            eprintln!("TKMVIEWER_TEST_PG not set; skipping");
            return;
        };
        let db = DbTarget::from_arg(&url);
        assert!(matches!(db, DbTarget::Postgres(_)), "not a PostgreSQL URL");
        round_trip(db.clone(), &format!("tkmviewer-test-{}", std::process::id()));
        // In the same test, so the two never run at once: this one drops
        // every TkmViewer table on that server (use a scratch database).
        logs_and_reinit(db, "logs");
    }

    /// Records a session with logs, then reinitializes the database.
    fn logs_and_reinit(db: DbTarget, hash: &str) {
        reinit(&db).unwrap();
        {
            let rec = Recorder::open(&db).unwrap();
            rec.begin_session(monitor::SessionInfo { hash: hash.into(), ..Default::default() }, DeviceTarget::default(), 1000);
            rec.sample(Arc::new(Sample {
                times: Times { system: 100, monotonic: 50, receive: 101 },
                payload: Payload::LogPackage(logger::LogPackage {
                    entry: vec![
                        logger::LogEntry { app_name: "app".into(), pid: 9, cpid: 3, cid: u64::MAX, prio: 1, message: "it's broken".into(), system_time_sec: 98, system_time_usec: 999_999, monotonic_time_sec: 48, monotonic_time_usec: 7 },
                        logger::LogEntry { app_name: "b".into(), prio: 4, message: "ok".into(), system_time_sec: 99, monotonic_time_sec: 49, ..Default::default() },
                    ],
                }),
            }));
            rec.end_session(2000);
            assert_eq!(*rec.stats.last_error.lock().unwrap(), None);
        }
        let sessions = list_sessions(&db).unwrap();
        assert_eq!(sessions.len(), 1);
        let mut got = vec![];
        load_session(&db, sessions[0].id, |s| got.push(s), |_| {}).unwrap();
        let logs: Vec<_> = got
            .iter()
            .filter_map(|s| match &s.payload {
                Payload::LogPackage(l) => Some((s.times, l.entry[0].clone())),
                _ => None,
            })
            .collect();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].0, Times { system: 98, monotonic: 48, receive: 101 });
        let e = &logs[0].1;
        assert_eq!((e.app_name.as_str(), e.pid, e.cpid, e.cid, e.prio, e.message.as_str()), ("app", 9, 3, u64::MAX, 1, "it's broken"));
        assert_eq!((e.system_time_sec, e.system_time_usec, e.monotonic_time_sec, e.monotonic_time_usec), (98, 999_999, 48, 7));
        assert_eq!(logs[1].1.message, "ok");
        reinit(&db).unwrap();
        assert!(list_sessions(&db).unwrap().is_empty());
    }

    #[test]
    fn logs_and_reinit_sqlite() {
        let path = tmp("logs");
        // An old database without tkmLogs and with a stray row.
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(&CREATE_TABLES.replace("CREATE TABLE IF NOT EXISTS tkmLogs", "CREATE TABLE IF NOT EXISTS tkmOld")).unwrap();
            c.execute("INSERT INTO tkmDevices (Hash,Name,Address,Port) VALUES ('d','d','a',1)", []).unwrap();
        }
        logs_and_reinit(DbTarget::Sqlite(path.clone()), "logs");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tables_without_added_columns_are_migrated() {
        let path = tmp("cpid");
        {
            let c = Connection::open(&path).unwrap();
            let mut old = CREATE_TABLES.to_string();
            for (_, column) in ADDED_COLUMNS {
                old = old.replace(&format!(" {column} INTEGER NOT NULL,"), "");
            }
            c.execute_batch(&old).unwrap();
            for (table, column) in ADDED_COLUMNS {
                assert!(!existing_columns(&c, table).unwrap().contains(*column));
            }
        }
        let c = open_rw(&path).unwrap();
        for (table, column) in ADDED_COLUMNS {
            assert!(existing_columns(&c, table).unwrap().contains(*column), "{table}.{column}");
        }
        drop(c);
        // Opening again leaves it alone.
        open_rw(&path).unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn database_arguments() {
        assert_eq!(DbTarget::from_arg("rec.db"), DbTarget::Sqlite(PathBuf::from("rec.db")));
        let DbTarget::Postgres(c) = DbTarget::from_arg("postgresql://tkm:secret@db.example:5433/tm") else { panic!("not postgres") };
        assert_eq!((c.host.as_str(), c.port, c.dbname.as_str(), c.user.as_str(), c.password.as_str()), ("db.example", 5433, "tm", "tkm", "secret"));
        let DbTarget::Postgres(c) = DbTarget::from_arg("postgres://tkm@db.example") else { panic!("not postgres") };
        assert_eq!((c.port, c.dbname.as_str()), (5432, "taskmonitor"));
    }
}
