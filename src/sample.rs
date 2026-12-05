//! A decoded `monitor::Data` message: typed payload plus its three timestamps.

use crate::proto::monitor::{self, data::What};
use crate::wire::{WireError, unpack};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Times {
    /// CLOCK_REALTIME on the device, seconds.
    pub system: u64,
    /// CLOCK_MONOTONIC on the device, seconds.
    pub monotonic: u64,
    /// Host time on arrival, seconds.
    pub receive: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum TimeSource {
    System,
    #[default]
    Monotonic,
    Receive,
}

impl TimeSource {
    pub const ALL: [TimeSource; 3] = [TimeSource::System, TimeSource::Monotonic, TimeSource::Receive];

    pub fn label(self) -> &'static str {
        match self {
            TimeSource::System => "System time",
            TimeSource::Monotonic => "Monotonic time",
            TimeSource::Receive => "Receive time",
        }
    }

    pub fn column(self) -> &'static str {
        match self {
            TimeSource::System => "SystemTime",
            TimeSource::Monotonic => "MonotonicTime",
            TimeSource::Receive => "ReceiveTime",
        }
    }
}

impl Times {
    pub fn get(&self, src: TimeSource) -> u64 {
        match src {
            TimeSource::System => self.system,
            TimeSource::Monotonic => self.monotonic,
            TimeSource::Receive => self.receive,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Payload {
    ProcAcct(monitor::ProcAcct),
    ProcInfo(monitor::ProcInfo),
    ProcEvent(monitor::ProcEvent),
    ContextInfo(monitor::ContextInfo),
    SysProcStat(monitor::SysProcStat),
    SysProcPressure(monitor::SysProcPressure),
    SysProcMemInfo(monitor::SysProcMemInfo),
    SysProcDiskStats(monitor::SysProcDiskStats),
    SysProcBuddyInfo(monitor::SysProcBuddyInfo),
    SysProcWireless(monitor::SysProcWireless),
    SysProcVmStat(monitor::SysProcVmStat),
}

#[derive(Debug, Clone)]
pub struct Sample {
    pub times: Times,
    pub payload: Payload,
}

impl Sample {
    /// Decode a Data message. `receive` is the host time to record.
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

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
