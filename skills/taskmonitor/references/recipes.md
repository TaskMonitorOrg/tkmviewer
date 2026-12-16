# Analysis recipes

SQL for `tkm_query.py sql "..."`. Replace `3` with the session id. Unless
noted, each query runs on SQLite and PostgreSQL alike. Deltas use `LAG(x, 1, x)` so the first sample counts as 0 instead of
NULL (PostgreSQL sorts NULL first in `DESC`). Times are device
`SystemTime` epoch seconds; to show them as UTC text use
`datetime(SystemTime, 'unixepoch')` in SQLite or
`to_timestamp(SystemTime) AT TIME ZONE 'UTC'` in PostgreSQL.

## Find the problem window

Errors per minute, to spot bursts:

```sql
SELECT SystemTime / 60 * 60 AS minute, COUNT(*) AS errors
FROM tkmLogs WHERE SessionId = 3 AND Priority <= 1
GROUP BY minute ORDER BY errors DESC LIMIT 20
```

Lowest available memory and when:

```sql
SELECT SystemTime, MemAvailPercent, MemAvail, SwapFreePercent
FROM tkmSysProcMemInfo WHERE SessionId = 3
ORDER BY MemAvailPercent, SystemTime LIMIT 10
```

Pressure peaks:

```sql
SELECT SystemTime, CPUSomeAvg10, MEMSomeAvg10, MEMFullAvg10, IOFullAvg10
FROM tkmSysProcPressure WHERE SessionId = 3
ORDER BY MEMFullAvg10 DESC LIMIT 10
```

Then narrow every later query with `AND SystemTime BETWEEN a AND b`.

## Errors

```sql
SELECT AppName, COUNT(*) AS n FROM tkmLogs
WHERE SessionId = 3 AND Priority <= 1
GROUP BY AppName ORDER BY n DESC
```

The distinct messages of one app, most frequent first:

```sql
SELECT Message, COUNT(*) AS n, MIN(SystemTime) AS first, MAX(SystemTime) AS last
FROM tkmLogs WHERE SessionId = 3 AND AppName = 'myservice' AND Priority <= 2
GROUP BY Message ORDER BY n DESC LIMIT 30
```

Filter by text with `Message LIKE '%timeout%'` (case-sensitive in
PostgreSQL; use `ILIKE` there).

## Out of memory

When the kernel OOM killer fired (vmstat counter deltas):

```sql
SELECT SystemTime, OOMKill - LAG(OOMKill, 1, OOMKill) OVER (ORDER BY SystemTime) AS kills
FROM tkmSysProcVMStat WHERE SessionId = 3
ORDER BY kills DESC LIMIT 10
```

Kernel lines that name the victim:

```sql
SELECT SystemTime, AppName, Message FROM tkmLogs
WHERE SessionId = 3 AND (Message LIKE '%Out of memory%' OR Message LIKE '%oom-kill%'
  OR Message LIKE '%invoked oom-killer%')
ORDER BY SystemTime
```

Processes last seen just before a time `T` (candidates that died):

```sql
SELECT Comm, PID, MAX(SystemTime) AS last_seen, MAX(MemRSS) AS peak_rss_kb
FROM tkmProcInfo WHERE SessionId = 3 AND SystemTime BETWEEN T - 120 AND T + 120
GROUP BY Comm, PID HAVING MAX(SystemTime) < T + 5
ORDER BY peak_rss_kb DESC
```

Also check exits killed by signal 9 (see `references/logs.md`).

## Memory pressure

Direct reclaim and compaction stalls per sample:

```sql
SELECT SystemTime,
  PGScanDirect - LAG(PGScanDirect, 1, PGScanDirect) OVER (ORDER BY SystemTime) AS direct_scan,
  PGStealDirect - LAG(PGStealDirect, 1, PGStealDirect) OVER (ORDER BY SystemTime) AS direct_steal,
  CompactStall - LAG(CompactStall, 1, CompactStall) OVER (ORDER BY SystemTime) AS compact_stalls,
  PGmajfault - LAG(PGmajfault, 1, PGmajfault) OVER (ORDER BY SystemTime) AS major_faults
FROM tkmSysProcVMStat WHERE SessionId = 3 ORDER BY SystemTime
```

Processes that waited on memory (taskstats, ns):

```sql
SELECT AcComm, AcPid, MAX(FreePagesDelayTotal) AS free_pages_ns,
  MAX(ThrashingDelayTotal) AS thrashing_ns, MAX(HiwaterRss) AS peak_rss_kb
FROM tkmProcAcct WHERE SessionId = 3
GROUP BY AcComm, AcPid ORDER BY thrashing_ns DESC LIMIT 15
```

## Memory growth (leak suspects)

```sql
SELECT Comm, PID, MIN(MemRSS) AS min_kb, MAX(MemRSS) AS max_kb,
  MAX(MemRSS) - MIN(MemRSS) AS growth_kb, MIN(SystemTime) AS from_t, MAX(SystemTime) AS to_t
FROM tkmProcInfo WHERE SessionId = 3
GROUP BY Comm, PID HAVING COUNT(*) > 10
ORDER BY growth_kb DESC LIMIT 15
```

Then export the RSS series of the top few and plot them:

```sql
SELECT SystemTime, Comm, MemRSS FROM tkmProcInfo
WHERE SessionId = 3 AND Comm IN ('a', 'b') ORDER BY SystemTime
```

Growth that keeps rising after load settles, or `FDCount` climbing with it,
is the stronger leak signal.

## CPU

```sql
SELECT Comm, AVG(CpuPercent) AS avg_cpu, MAX(CpuPercent) AS peak_cpu
FROM tkmProcInfo WHERE SessionId = 3
GROUP BY Comm ORDER BY avg_cpu DESC LIMIT 15
```

A pinned core or I/O wait:

```sql
SELECT CPUStatName, AVG(CPUStatAll) AS avg_all, MAX(CPUStatAll) AS max_all,
  AVG(CPUStatIow) AS avg_iow
FROM tkmSysProcStat WHERE SessionId = 3 GROUP BY CPUStatName ORDER BY CPUStatName
```

Per-context (container or cgroup) totals:

```sql
SELECT ContextName, AVG(TotalCpuPercent) AS avg_cpu, MAX(TotalMemRSS) AS peak_rss_kb
FROM tkmContextInfo WHERE SessionId = 3 GROUP BY ContextName ORDER BY avg_cpu DESC
```

## Crash loops and process churn

```sql
SELECT SystemTime, ForkCount, ExecCount, ExitCount FROM tkmProcEvent
WHERE SessionId = 3 ORDER BY ExecCount DESC LIMIT 10
```

The same name with many PIDs:

```sql
SELECT Comm, COUNT(DISTINCT PID) AS pids, MIN(SystemTime) AS first, MAX(SystemTime) AS last
FROM tkmProcInfo WHERE SessionId = 3
GROUP BY Comm HAVING COUNT(DISTINCT PID) > 3 ORDER BY pids DESC
```

## Disks

Busy time per sample (ms of I/O in the interval):

```sql
SELECT SystemTime, Name, IOSpent - LAG(IOSpent, 1, IOSpent) OVER (PARTITION BY Name ORDER BY SystemTime) AS io_ms
FROM tkmSysProcDiskStats WHERE SessionId = 3 ORDER BY io_ms DESC LIMIT 20
```

## Comparing sessions

Run the same aggregate with `SessionId IN (3, 4, 5)` and `GROUP BY SessionId`,
for example the peak RSS of one process across runs:

```sql
SELECT SessionId, MAX(MemRSS) AS peak_rss_kb FROM tkmProcInfo
WHERE SessionId IN (3, 4, 5) AND Comm = 'myservice' GROUP BY SessionId
```
