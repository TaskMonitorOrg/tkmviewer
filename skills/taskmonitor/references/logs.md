# Log entries: TaskMonitor and kernel lines

## TaskMonitor's own log lines

TaskMonitor logs process events at debug level under its own app name
(usually `taskmonitor` or `TKM`), so they exist only when it ran with debug
logging. Formats:

- `proc.event[fork]: parent_pid=P parent_tgid=T child_pid=C child_tgid=CT`
- `proc.event[exec]: process_pid=P process_tgid=T` (the process replaced its image)
- `proc.event[exit]: process_pid=P process_tgid=T exit_code=S`
- `proc.event[uid]: process_pid=P process_tgid=T ruid=R euid=E` (and `gid`)

`exit_code` is the raw kernel wait status: for a normal exit the exit code is
`S >> 8` (`S / 256`); when `S & 0x7f` is non-zero the process was killed by
that signal (9 SIGKILL, e.g. by the OOM killer; 11 SIGSEGV; 6 SIGABRT;
15 SIGTERM), and `S & 0x80` means a core dump. A thread exit has
`process_pid != process_tgid`; a process exit has them equal. Join an exit's
PID with `tkmProcInfo.PID` (nearest earlier snapshot) to get its name.
In SQLite, extract numbers with `substr`/`instr`, for example:

```sql
SELECT SystemTime,
  CAST(substr(Message, instr(Message,'process_pid=')+12) AS INTEGER) AS pid,
  CAST(substr(Message, instr(Message,'exit_code=')+10) AS INTEGER) AS status
FROM tkmLogs WHERE SessionId = ? AND Message LIKE 'proc.event[exit]%'
```

In PostgreSQL use `substring` with a pattern instead:

```sql
SELECT SystemTime,
  CAST(substring(Message from 'process_pid=([0-9]+)') AS INTEGER) AS pid,
  CAST(substring(Message from 'exit_code=([0-9]+)') AS INTEGER) AS status
FROM tkmLogs WHERE SessionId = 3 AND Message LIKE 'proc.event[exit]%'
```

Decode the status in SQL (both databases): `status / 256 AS exit_code`,
`status % 128 AS signal`, `(status / 128) % 2 AS core_dumped`.

Other TaskMonitor lines worth knowing: `ProcEvent source lost. Terminate
taskmonitor`, `ProcEvent kernel closed connection`, `ProcEvent NetLink buffer
space error` (events were lost), `Fail to update info data for PID`, `Proc
smaps_rollup file parse error`, `Failed to set nice value`, systemd watchdog
messages.

Kernel messages, when the device forwards them (AppName such as `kernel`),
include `Out of memory: Killed process P (name)`, `oom-kill:`, `invoked
oom-killer`, `segfault at`, `BUG:`, `WARNING:`, `hung_task`, `Call trace`.

