// SPDX-License-Identifier: GPL-3.0-or-later

//! A decoded `monitor::Data` message: typed payload plus its three timestamps.
//!
//! Every sample TaskMonitor sends is a `Data` message whose payload is a
//! `google.protobuf.Any`. [`Sample::from_data`] unpacks it into a
//! [`Payload`] variant so the rest of the app ([`crate::model`],
//! [`crate::store`]) works with typed messages.

use crate::proto::logger;
use crate::proto::monitor::{self, data::What};
use crate::wire::{WireError, unpack};

/// The three clocks every sample is stamped with.
///
/// The TkmReader schema stores all three (`SystemTime`, `MonotonicTime`,
/// `ReceiveTime` columns) and the UI lets the user pick one for the chart
/// axes ([`TimeSource`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Times {
    /// CLOCK_REALTIME on the device, seconds.
    pub system: u64,
    /// CLOCK_MONOTONIC on the device, seconds.
    pub monotonic: u64,
    /// Host time on arrival, seconds.
    pub receive: u64,
}

/// Which of the [`Times`] clocks the charts and the timeline use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum TimeSource {
    /// Device wall clock (`CLOCK_REALTIME`); shown as local time of day.
    System,
    /// Device `CLOCK_MONOTONIC`; shown as raw seconds since boot.
    #[default]
    Monotonic,
    /// Host time when the sample arrived; shown as local time of day.
    Receive,
}

impl TimeSource {
    /// Every time source, in the order the UI lists them.
    pub const ALL: [TimeSource; 3] = [TimeSource::System, TimeSource::Monotonic, TimeSource::Receive];

    /// Name shown in combo boxes, e.g. `"Monotonic time"`.
    pub fn label(self) -> &'static str {
        match self {
            TimeSource::System => "System time",
            TimeSource::Monotonic => "Monotonic time",
            TimeSource::Receive => "Receive time",
        }
    }

    /// Column name of this clock in the TkmReader schema tables.
    ///
    /// # Returns
    /// `"SystemTime"`, `"MonotonicTime"` or `"ReceiveTime"`.
    pub fn column(self) -> &'static str {
        match self {
            TimeSource::System => "SystemTime",
            TimeSource::Monotonic => "MonotonicTime",
            TimeSource::Receive => "ReceiveTime",
        }
    }
}

impl Times {
    /// Reads one clock.
    ///
    /// # Arguments
    /// * `src` - The clock to read.
    ///
    /// # Returns
    /// The time in seconds on that clock.
    pub fn get(&self, src: TimeSource) -> u64 {
        match src {
            TimeSource::System => self.system,
            TimeSource::Monotonic => self.monotonic,
            TimeSource::Receive => self.receive,
        }
    }
}

/// Typed content of a `monitor::Data` message, one variant per
/// `Data.What` value (the TaskMonitor data sources).
#[derive(Debug, Clone)]
pub enum Payload {
    /// Per-process taskstats accounting (delays, CPU, memory).
    ProcAcct(monitor::ProcAcct),
    /// Process list with CPU and memory use (from /proc/PID/stat).
    ProcInfo(monitor::ProcInfo),
    /// Netlink process event counters (fork, exec, exit, uid, gid).
    ProcEvent(monitor::ProcEvent),
    /// Per-context (cgroup/container) totals.
    ContextInfo(monitor::ContextInfo),
    /// /proc/stat CPU usage, total and per core.
    SysProcStat(monitor::SysProcStat),
    /// /proc/pressure PSI averages for CPU, memory and I/O.
    SysProcPressure(monitor::SysProcPressure),
    /// /proc/meminfo.
    SysProcMemInfo(monitor::SysProcMemInfo),
    /// /proc/diskstats.
    SysProcDiskStats(monitor::SysProcDiskStats),
    /// /proc/buddyinfo free blocks per order.
    SysProcBuddyInfo(monitor::SysProcBuddyInfo),
    /// /proc/net/wireless link quality.
    SysProcWireless(monitor::SysProcWireless),
    /// /proc/vmstat counters.
    SysProcVmStat(monitor::SysProcVmStat),
    /// Log entries the device collected since its previous package
    /// (`monitor::LogPackage` unwrapped to the `logger::LogPackage` it carries).
    LogPackage(logger::LogPackage),
}

/// One decoded sample: payload plus the clocks it was taken at.
#[derive(Debug, Clone)]
pub struct Sample {
    /// When the sample was taken (device clocks) and received (host).
    pub times: Times,
    /// The decoded message.
    pub payload: Payload,
}

impl Sample {
    /// Decodes a `monitor::Data` message.
    ///
    /// # Arguments
    /// * `data` - The message as received or as stored in the database.
    /// * `receive` - Host time, in seconds, to record as the receive time.
    ///
    /// # Returns
    /// `Ok(Some(sample))` for a known data source, `Ok(None)` when the
    /// message has no payload or a `what` value this build doesn't know
    /// (newer TaskMonitor), so callers can skip it.
    ///
    /// # Errors
    /// [`WireError`] when the `Any` payload doesn't decode as the type its
    /// `what` names.
    pub fn from_data(data: &monitor::Data, receive: u64) -> Result<Option<Self>, WireError> {
        let Some(any) = data.payload.as_ref() else {
            return Ok(None);
        };
        let Ok(what) = What::try_from(data.what) else {
            return Ok(None);
        };
        let payload = match what {
            What::ProcAcct => Payload::ProcAcct(unpack(any)?),
            What::ProcInfo => Payload::ProcInfo(unpack(any)?),
            What::ProcEvent => Payload::ProcEvent(unpack(any)?),
            What::ContextInfo => Payload::ContextInfo(unpack(any)?),
            What::SysProcStat => Payload::SysProcStat(unpack(any)?),
            What::SysProcPressure => Payload::SysProcPressure(unpack(any)?),
            What::SysProcMemInfo => Payload::SysProcMemInfo(unpack(any)?),
            What::SysProcDiskStats => Payload::SysProcDiskStats(unpack(any)?),
            What::SysProcBuddyInfo => Payload::SysProcBuddyInfo(unpack(any)?),
            What::SysProcWireless => Payload::SysProcWireless(unpack(any)?),
            What::SysProcVmStat => Payload::SysProcVmStat(unpack(any)?),
            What::LogPackage => Payload::LogPackage(unpack::<monitor::LogPackage>(any)?.pkg.unwrap_or_default()),
        };
        Ok(Some(Sample {
            times: Times {
                system: data.system_time_sec,
                monotonic: data.monotonic_time_sec,
                receive,
            },
            payload,
        }))
    }
}

/// Current host wall-clock time.
///
/// # Returns
/// Seconds since the Unix epoch, or `0` if the clock is before 1970.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
