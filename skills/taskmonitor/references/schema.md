# TaskMonitor database schema

The TkmReader schema that TkmViewer (SQLite) and TkmCollector (PostgreSQL)
write. PostgreSQL folds the names to lower case; unquoted names in queries
work the same on both.

## Clocks

Every data row has three clock columns:

- `SystemTime`: device wall clock, Unix epoch seconds (UTC). Use it to talk to
  people ("at 14:05:12") and to line rows up across tables.
- `MonotonicTime`: device CLOCK_MONOTONIC seconds (uptime, survives clock jumps).
- `ReceiveTime`: host wall clock when TkmViewer received the sample.

`tkmLogs` also has `SystemTimeUsec` and `MonotonicTimeUsec`: the same instants
with microseconds (0 when the device's LibTaskMonitor is older than 1.4.1).
Rows of one snapshot (all processes, all cores, all disks) share the same
timestamps. Sampling intervals come from the device (fast lane often 1-5 s,
slow lanes 10-60 s), so join tables on time ranges, not on equal timestamps.

## Tables

- `tkmDevices(Id, Hash, Name, Address, Port)`.
- `tkmSessions(Id, Name, Hash, CoreCount, StartTimestamp, EndTimestamp, Device)`:
  one row per recorded connection. `Hash` is the device's 64-bit session hash
  as decimal text; TkmViewer shows and copies it as 16-digit hex
  (`16059509378876591539` = `DEDED6B172FE4DB3`). Start/End are host epoch seconds; End is 0
  while a session is open or when the viewer stopped abruptly. Every data table
  has `SessionId` referencing `tkmSessions.Id`. Always filter by `SessionId`.
- `tkmSysProcStat(CPUStatName, CPUStatAll, CPUStatUsr, CPUStatSys, CPUStatIow)`:
  /proc/stat as percentages of one core over the last interval. `CPUStatName`
  is `cpu` for the whole system and `cpu0`, `cpu1`, ... per core.
- `tkmSysProcMemInfo`: /proc/meminfo in kB (`MemTotal, MemFree, MemAvail,
  MemCached, Active, Inactive, Slab, KReclaimable, SReclaimable, SUnreclaim,
  KernelStack, SwapTotal, SwapFree, SwapCached, CmaTotal, CmaFree`) plus
  `MemAvailPercent` and `SwapFreePercent` (0-100). Low `MemAvailPercent`
  (under ~10) means memory pressure.
- `tkmSysProcPressure`: PSI from /proc/pressure. `CPUSomeAvg10/60/300`,
  `MEMSomeAvg10...`, `MEMFullAvg10...`, `IOSome...`, `IOFull...` are percentages
  of wall time some/all tasks were stalled; `...Total` are cumulative stall
  microseconds. MEMFullAvg10 above a few percent is serious memory pressure;
  CPUSomeAvg10 above ~20-30 means CPU contention.
- `tkmSysProcVMStat`: /proc/vmstat counters, cumulative since boot. Use deltas
  between consecutive rows (`LAG()` window function). `OOMKill` increasing means
  the kernel OOM killer fired. `PGScanDirect`, `PGStealDirect` and
  `CompactStall` rising mean direct reclaim/compaction (allocation stalls);
  `PSwpin/PSwpout` swapping; `PGmajfault` major page faults (reads from disk,
  thrashing when high).
- `tkmSysProcDiskStats(Major, Minor, Name, ReadsCompleted, ReadsMerged,
  ReadsSpent, WritesCompleted, WritesMerged, WritesSpent, IOInProgress, IOSpent,
  IOWeightedMs)`: /proc/diskstats per device, cumulative (use deltas); times in ms.
- `tkmSysProcBuddyInfo(Name, Zone, Data)`: /proc/buddyinfo, `Data` is the
  space-separated free block counts per order 0..10. Few high-order blocks
  means fragmentation.
- `tkmSysProcWireless(Name, Status, QualityLink, QualityLevel, QualityNoise,
  Discarded*, MissedBeacon)`: /proc/net/wireless per interface.
- `tkmProcInfo(Comm, PID, PPID, CPID, ContextId, ContextName, CpuTime,
  CpuPercent, MemRSS, MemPSS, FDCount)`: one row per monitored process per
  snapshot. `CpuTime` is utime+stime in clock ticks (usually 100 per second),
  `CpuPercent` the share of one core over the last interval (can exceed 100 on
  multi-core), `MemRSS`/`MemPSS` in kB from smaps_rollup, `FDCount` open file
  descriptors. A PID that stops appearing exited; one that appears started.
  `ContextId`/`ContextName` group processes by cgroup/container context.
- `tkmContextInfo(ContextId, ContextName, TotalCpuTime, TotalCpuPercent,
  TotalMemRSS, TotalMemPSS, TotalFDCount)`: per-context totals.
- `tkmProcAcct`: Linux taskstats per process (`AcComm, AcPid, AcPPid, AcUTime,
  AcSTime` in µs, `CpuDelayTotal`, `BlkIODelayTotal`, `SwapinDelayTotal`,
  `FreePagesDelayTotal`, `ThrashingDelayTotal` in ns with their `...Count` and
  `...Average`, `HiwaterRss`/`HiwaterVm` peak memory in kB, I/O byte counters).
  High `FreePagesDelay` or `ThrashingDelay` means the process waited on memory.
- `tkmProcEvent(ForkCount, ExecCount, ExitCount, UIdCount, GIdCount)`: netlink
  process event counters per interval. Spikes mean process churn (crash loops,
  scripts spawning many short-lived processes).
- `tkmLogs(AppName, PID, CPID, ContextId, Priority, Message, SystemTimeUsec,
  MonotonicTimeUsec)`: system log entries forwarded by TaskMonitor. `PID` is in
  the root PID namespace, `CPID` the same process as seen inside its own
  namespace (container). `ContextId` matches `tkmProcInfo.ContextId` (stored as
  text). `Priority`: 0 fatal, 1 error, 2 warn, 3 notice, 4 info, 5 debug,
  6 verbose (lower is more severe; errors are `Priority <= 1`).

Older databases may lack newer columns (`CPID`, `...Usec`); `tkm_query.py schema`
shows what this database has.

