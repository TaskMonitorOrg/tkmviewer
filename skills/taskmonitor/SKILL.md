---
name: taskmonitor
description: Analyse TaskMonitor data recorded by TkmViewer or TkmCollector (SQLite or PostgreSQL) to find why an embedded Linux device misbehaved. Use for questions about recorded sessions, device logs, errors, OOM kills, memory or CPU pressure, memory growth, process crashes or restarts.
---

# TaskMonitor data analysis

TaskMonitor is a daemon on an embedded Linux device. It samples `/proc`,
netlink process events and the system logger and streams them to TkmViewer
(desktop viewer, SQLite) or TkmCollector (server, PostgreSQL). Each recorded
connection is a *session*; every data row belongs to one through `SessionId`.
Your job is to read that database and explain what the device did.

## Connecting

Use `scripts/tkm_query.py` (Python 3, no packages; PostgreSQL needs `psql`).
It only reads: SQLite is opened read-only with `query_only`, PostgreSQL runs
in a read-only transaction, and queries stop after 30 s.

The database is, in order: `--db`, the `TKM_DB` environment variable, or
TkmViewer's default file (`~/Library/Application Support/tkmviewer/tkmviewer.db`
on macOS, `~/.local/share/tkmviewer/tkmviewer.db` on Linux,
`%APPDATA%\tkmviewer\tkmviewer.db` on Windows). PostgreSQL is a URL:
`postgresql://user@host:5432/taskmonitor` (password from `~/.pgpass` or
`PGPASSWORD`). If no database is found, ask the user for the path or URL.

```sh
python3 scripts/tkm_query.py sessions            # what was recorded
python3 scripts/tkm_query.py summary 3           # health overview of session 3
python3 scripts/tkm_query.py summary DEDED6B172FE4DB3   # same, by session hash
python3 scripts/tkm_query.py schema tkmLogs      # columns of a table
python3 scripts/tkm_query.py sql "SELECT ..."    # any one read-only statement
python3 scripts/tkm_query.py --format csv --out /tmp/rss.csv sql "SELECT ..."
```

### Session hashes from TkmViewer

Users often paste a session as TkmViewer copies it: a 16-digit hex hash
(`DEDED6B172FE4DB3`) or "Name (DEDED6B172FE4DB3)". The database stores that
hash as the decimal of the same 64-bit number in `tkmSessions.Hash` (here
`16059509378876591539`); in Python, `int("DEDED6B172FE4DB3", 16)`. SQL needs
the numeric `tkmSessions.Id`, so look it up first:
`tkm_query.py sessions DEDED6B172FE4DB3` prints that session with its Id
(`sessions` and `summary` accept the Id, the hex hash, the decimal hash or
the pasted "Name (HASH)"). The `sessions` list shows hashes in hex, as
TkmViewer does.

Output is an aligned table by default, or `--format csv|tsv|json`; at most
`--limit` rows (500) are printed and a note says when rows were cut.

## Knowledge

- `references/schema.md`: clocks, every table and its units, what values
  mean (read it before writing queries on a table you have not used).
- `references/logs.md`: log priorities, TaskMonitor's own lines including
  `proc.event[fork|exec|exit]` with exit status decoding, kernel OOM and
  crash lines.
- `references/recipes.md`: SQL for errors, OOM, memory pressure, memory
  growth, CPU, crash loops, disks and comparing sessions.

Essentials to keep in mind:

- Always filter by `SessionId` (and a `SystemTime` range once you know the
  window). Tables can hold millions of rows.
- `SystemTime` is the device wall clock in epoch seconds (UTC); use it to
  line up tables. Samples of different tables have different timestamps, so
  join on time ranges, not on equal times.
- Memory values are kB; `CpuPercent` is a share of one core (can exceed 100);
  vmstat and diskstats counters are cumulative, so use deltas (`LAG()`).
- `tkmLogs.Priority`: 0 fatal, 1 error, 2 warn, 3 notice, 4 info, 5 debug,
  6 verbose. Errors are `Priority <= 1`.

## How to work

1. Pick the sessions: `sessions`, then the one the user means (device, time,
   name, or the hash they pasted). For "the problem" without a time, run `summary` and look for the
   worst moment.
2. Find the window: error bursts, OOM kill deltas, the `MemAvailPercent`
   minimum, PSI peaks. Then zoom in and correlate across tables on
   `SystemTime`: which processes grew, which logged errors, which exited.
3. Keep results small: aggregate (`GROUP BY`, `MAX`, `AVG`), bucket time
   (`SystemTime / 60 * 60`), use `LIMIT`.
4. Show the evidence: quote the decisive log lines with their UTC time, give
   small tables for rankings, and for anything over time export CSV and plot
   it (for example with matplotlib) when the environment allows.
5. Answer with what happened, when (UTC unless the user prefers otherwise),
   which processes, the evidence, and what to check next. Say plainly when
   the data cannot show something, for example process events when
   TaskMonitor did not run with debug logging.

The user may also give skill files or notes about the target device (board,
services, known issues); read them and use their names and expectations.
