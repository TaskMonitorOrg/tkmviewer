#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Read-only queries on a TaskMonitor database recorded by TkmViewer.

Works on TkmViewer's SQLite file and on a PostgreSQL database with the
TkmCollector schema. Every connection is read-only: SQLite is opened with
mode=ro and query_only, PostgreSQL runs in a READ ONLY transaction. Queries
stop after --timeout seconds.

The database is, in order: --db, the TKM_DB environment variable, or
TkmViewer's default SQLite file. A PostgreSQL database is given as a
postgresql://user[:password]@host[:port]/dbname URL (it needs `psql`).

Commands:
  sessions [SESSION]    recorded sessions with device, hash and time span,
                        or only the one SESSION names
  schema [TABLE]        tables and columns
  sql "SELECT ..."      one read-only statement ("-" reads it from stdin)
  summary SESSION       a quick health overview of one session

SESSION is the session Id (tkmSessions.Id) or its hash, either as the
16-digit hex TkmViewer shows and copies (DEDED6B172FE4DB3) or as the decimal
stored in tkmSessions.Hash. TkmViewer's "Copy name and hash" text,
"Name (DEDED6B172FE4DB3)", works too.

Examples:
  tkm_query.py sessions
  tkm_query.py sessions DEDED6B172FE4DB3
  tkm_query.py --format csv --out mem.csv sql "SELECT SystemTime, MemAvailPercent
      FROM tkmSysProcMemInfo WHERE SessionId = 3 ORDER BY SystemTime"
  TKM_DB=postgresql://viewer@db.local/taskmonitor tkm_query.py summary 12
"""

import argparse
import csv
import io
import json
import re
import os
import platform
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path


def default_db() -> Path:
    """TkmViewer's default SQLite file for this platform."""
    home = Path.home()
    system = platform.system()
    if system == "Darwin":
        base = home / "Library" / "Application Support"
    elif system == "Windows":
        base = Path(os.environ.get("APPDATA", home / "AppData" / "Roaming"))
    else:
        base = Path(os.environ.get("XDG_DATA_HOME", home / ".local" / "share"))
    return base / "tkmviewer" / "tkmviewer.db"


class Result:
    """Columns, rows and whether rows were cut at the limit."""

    def __init__(self, columns, rows, truncated=False):
        self.columns = columns
        self.rows = rows
        self.truncated = truncated


class Sqlite:
    """A read-only SQLite connection."""

    def __init__(self, path: Path, timeout: float):
        if not path.is_file():
            sys.exit(f"tkm_query: no database file at {path} (set --db or TKM_DB)")
        uri = "file:" + str(path.resolve()).replace("?", "%3f").replace("#", "%23") + "?mode=ro"
        self.conn = sqlite3.connect(uri, uri=True, timeout=5)
        self.conn.execute("PRAGMA query_only = ON")
        self.timeout = timeout
        self.kind = "sqlite"

    def query(self, sql: str, limit: int) -> Result:
        deadline = time.monotonic() + self.timeout
        # A non-zero return aborts the statement ("interrupted").
        self.conn.set_progress_handler(lambda: int(time.monotonic() > deadline), 10000)
        try:
            cur = self.conn.execute(sql.strip().rstrip(";"))
        except sqlite3.OperationalError as e:
            if "interrupted" in str(e):
                sys.exit(f"tkm_query: the query took longer than {self.timeout:g} s")
            sys.exit(f"tkm_query: {e}")
        except sqlite3.Error as e:
            sys.exit(f"tkm_query: {e}")
        cols = [d[0] for d in cur.description or []]
        rows = cur.fetchmany(limit + 1)
        return Result(cols, rows[:limit], len(rows) > limit)

    def tables(self):
        r = self.query("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'tkm%' ORDER BY name", 1000)
        return [t for (t,) in r.rows]

    def columns(self, table: str):
        r = self.query(f"SELECT name, type FROM pragma_table_info('{table}')", 1000)
        return r.rows


class Postgres:
    """A read-only PostgreSQL connection through psql."""

    def __init__(self, url: str, timeout: float):
        self.psql = shutil.which("psql")
        if not self.psql:
            sys.exit("tkm_query: psql is needed for PostgreSQL databases")
        self.url = url
        self.timeout = timeout
        self.kind = "postgres"

    def query(self, sql: str, limit: int) -> Result:
        if statements(sql) > 1:
            sys.exit("tkm_query: You can only execute one statement at a time.")
        env = dict(os.environ)
        env["PGOPTIONS"] = (
            env.get("PGOPTIONS", "")
            + f" -c default_transaction_read_only=on -c statement_timeout={int(self.timeout * 1000)}"
        )
        env.setdefault("PGCONNECT_TIMEOUT", "10")
        p = subprocess.run(
            [self.psql, self.url, "-X", "-q", "--csv", "-v", "ON_ERROR_STOP=1", "-c", sql.strip().rstrip(";")],
            capture_output=True,
            text=True,
            env=env,
        )
        if p.returncode != 0:
            sys.exit("tkm_query: " + p.stderr.strip())
        reader = csv.reader(io.StringIO(p.stdout))
        rows = list(reader)
        if not rows:
            return Result([], [])
        cols, data = rows[0], rows[1:]
        return Result(cols, [tuple(num(v) for v in r) for r in data[:limit]], len(data) > limit)

    def tables(self):
        r = self.query(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = current_schema() "
            "AND table_name LIKE 'tkm%' ORDER BY table_name",
            1000,
        )
        return [t for (t,) in r.rows]

    def columns(self, table: str):
        r = self.query(
            "SELECT column_name, data_type FROM information_schema.columns WHERE table_schema = current_schema() "
            f"AND table_name = '{table.lower()}' ORDER BY ordinal_position",
            1000,
        )
        return r.rows


def statements(sql: str) -> int:
    """Counts the statements in `sql`, skipping quotes and comments."""
    n, i, s = 0, 0, sql.strip().rstrip(";")
    while i < len(s):
        c = s[i]
        if c in "'\"":
            j = s.find(c, i + 1)
            i = len(s) if j < 0 else j + 1
            continue
        if s.startswith("--", i):
            j = s.find("\n", i)
            i = len(s) if j < 0 else j + 1
            continue
        if s.startswith("/*", i):
            j = s.find("*/", i + 2)
            i = len(s) if j < 0 else j + 2
            continue
        if c == ";":
            n += 1
        i += 1
    return n + 1


def num(v: str):
    """CSV text from psql as int or float when it is one."""
    for t in (int, float):
        try:
            return t(v)
        except ValueError:
            pass
    return v


def text(v) -> str:
    """A cell for the aligned table: floats with at most 2 decimals."""
    if v is None:
        return ""
    if isinstance(v, float):
        return f"{v:.2f}".rstrip("0").rstrip(".")
    return str(v)


def connect(db: str, timeout: float):
    if db.startswith(("postgres://", "postgresql://")):
        return Postgres(db, timeout)
    return Sqlite(Path(db).expanduser(), timeout)


def emit(res: Result, fmt: str, out):
    """Writes a result as an aligned table, CSV, TSV or JSON."""
    if fmt == "csv" or fmt == "tsv":
        w = csv.writer(out, delimiter="," if fmt == "csv" else "\t", lineterminator="\n")
        w.writerow(res.columns)
        w.writerows(res.rows)
    elif fmt == "json":
        json.dump([dict(zip(res.columns, r)) for r in res.rows], out, indent=1, default=str)
        out.write("\n")
    else:
        cells = [[str(c) for c in res.columns]] + [[text(v) for v in r] for r in res.rows]
        widths = [min(60, max(len(r[i]) for r in cells)) for i in range(len(res.columns))]
        for n, r in enumerate(cells):
            out.write("  ".join(c[:60].ljust(w) for c, w in zip(r, widths)).rstrip() + "\n")
            if n == 0:
                out.write("  ".join("-" * w for w in widths) + "\n")
    if res.truncated:
        sys.stderr.write(f"tkm_query: only the first {len(res.rows)} rows are shown (raise --limit or aggregate)\n")


def epoch_text(db, col: str) -> str:
    """SQL turning an epoch-seconds column into UTC text."""
    if db.kind == "postgres":
        return f"to_char(to_timestamp({col}) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')"
    return f"datetime({col}, 'unixepoch')"


def hash_hex(h) -> str:
    """A stored session hash (decimal text) as the 16-digit hex TkmViewer shows."""
    try:
        return f"{int(h):016X}"
    except (TypeError, ValueError):
        return str(h)


def hash_candidates(arg: str):
    """Stored (decimal) hash values a session argument may mean.

    Accepts the hex form TkmViewer shows (with or without 0x), the decimal
    stored form, and "Name (HEX)" as copied by TkmViewer.
    """
    arg = arg.strip()
    m = re.search(r"\(([^()]*)\)\s*$", arg)
    if m:
        arg = m.group(1).strip()
    out = []
    h = arg[2:] if arg.lower().startswith("0x") else arg
    if re.fullmatch(r"[0-9A-Fa-f]{1,16}", h) and (len(h) == 16 or h != arg or not h.isdigit()):
        out.append(str(int(h, 16)))
    if arg.isdigit():
        out.append(str(int(arg)))
    return arg, out


def resolve_session(db, arg: str) -> int:
    """The tkmSessions.Id that `arg` names (Id, hex hash, decimal hash)."""
    plain, hashes = hash_candidates(arg)
    if not plain.isdigit() and not hashes:
        sys.exit(f"tkm_query: {arg!r} is not a session Id or hash (see: tkm_query.py sessions)")
    rows = db.query("SELECT Id, Hash FROM tkmSessions", 1_000_000).rows
    # A short plain number is an Id first; otherwise match the hash.
    if plain.isdigit() and len(plain) < 16 and any(int(i) == int(plain) for i, _ in rows):
        return int(plain)
    by_hash = [i for i, h in rows if str(h) in hashes]
    if by_hash:
        return int(by_hash[0])
    sys.exit(f"tkm_query: no session with Id or hash {arg!r} (see: tkm_query.py sessions)")


def with_hex_hash(res: Result) -> Result:
    """Shows the Hash column as the hex TkmViewer displays."""
    if "Hash" not in res.columns:
        return res
    i = res.columns.index("Hash")
    rows = [tuple(hash_hex(v) if n == i else v for n, v in enumerate(r)) for r in res.rows]
    return Result(res.columns, rows, res.truncated)


def sessions(db, sid=None) -> str:
    where = f"WHERE s.Id = {int(sid)} " if sid is not None else ""
    return (
        "SELECT s.Id, s.Name, s.Hash, d.Name AS Device, d.Address, s.CoreCount, "
        f"{epoch_text(db, 's.StartTimestamp')} AS StartUTC, "
        f"CASE WHEN s.EndTimestamp = 0 THEN 'open/unknown' ELSE {epoch_text(db, 's.EndTimestamp')} END AS EndUTC "
        f"FROM tkmSessions s JOIN tkmDevices d ON d.Id = s.Device {where}ORDER BY s.Id"
    )


def summary(db, sid: int, fmt: str, limit: int):
    """Prints a few overview queries for one session."""
    t = epoch_text(db, "MIN(SystemTime)")
    t2 = epoch_text(db, "MAX(SystemTime)")
    checks = [
        ("Time span (device clock, UTC)",
         f"SELECT {t} AS FirstUTC, {t2} AS LastUTC, COUNT(*) AS MemSamples FROM tkmSysProcMemInfo WHERE SessionId = {sid}"),
        ("Log entries by priority (0 fatal, 1 error, 2 warn, 3 notice, 4 info, 5 debug, 6 verbose)",
         f"SELECT Priority, COUNT(*) AS Entries FROM tkmLogs WHERE SessionId = {sid} GROUP BY Priority ORDER BY Priority"),
        ("Apps with the most errors (Priority <= 1)",
         f"SELECT AppName, COUNT(*) AS Errors FROM tkmLogs WHERE SessionId = {sid} AND Priority <= 1 "
         "GROUP BY AppName ORDER BY Errors DESC LIMIT 10"),
        ("Memory: lowest available, swap",
         f"SELECT MIN(MemAvailPercent) AS MinAvailPct, AVG(MemAvailPercent) AS AvgAvailPct, "
         f"MIN(SwapFreePercent) AS MinSwapFreePct, MAX(MemTotal) AS MemTotalKB FROM tkmSysProcMemInfo WHERE SessionId = {sid}"),
        ("OOM kills, direct reclaim and major faults over the session (vmstat deltas)",
         f"SELECT MAX(OOMKill) - MIN(OOMKill) AS OOMKills, MAX(PGScanDirect) - MIN(PGScanDirect) AS DirectScan, "
         f"MAX(CompactStall) - MIN(CompactStall) AS CompactStalls, MAX(PGmajfault) - MIN(PGmajfault) AS MajorFaults "
         f"FROM tkmSysProcVMStat WHERE SessionId = {sid}"),
        ("Pressure (PSI) peaks, % of time stalled",
         f"SELECT MAX(CPUSomeAvg10) AS CpuSome10, MAX(MEMSomeAvg10) AS MemSome10, MAX(MEMFullAvg10) AS MemFull10, "
         f"MAX(IOSomeAvg10) AS IoSome10, MAX(IOFullAvg10) AS IoFull10 FROM tkmSysProcPressure WHERE SessionId = {sid}"),
        ("Busiest cores (CPUStatAll, % of one core)",
         f"SELECT CPUStatName, AVG(CPUStatAll) AS AvgAll, MAX(CPUStatAll) AS MaxAll, MAX(CPUStatIow) AS MaxIowait "
         f"FROM tkmSysProcStat WHERE SessionId = {sid} GROUP BY CPUStatName ORDER BY CPUStatName"),
        ("Top processes by peak RSS (kB) and RSS growth",
         f"SELECT Comm, PID, MAX(MemRSS) AS PeakRSS, MAX(MemRSS) - MIN(MemRSS) AS GrowthRSS, MAX(FDCount) AS PeakFDs "
         f"FROM tkmProcInfo WHERE SessionId = {sid} GROUP BY Comm, PID ORDER BY PeakRSS DESC LIMIT 10"),
        ("Top processes by CPU (% of one core)",
         f"SELECT Comm, PID, AVG(CpuPercent) AS AvgCpu, MAX(CpuPercent) AS PeakCpu "
         f"FROM tkmProcInfo WHERE SessionId = {sid} GROUP BY Comm, PID ORDER BY AvgCpu DESC LIMIT 10"),
        ("Process churn (fork/exec/exit per interval)",
         f"SELECT SUM(ForkCount) AS Forks, SUM(ExecCount) AS Execs, SUM(ExitCount) AS Exits, MAX(ForkCount) AS PeakForks "
         f"FROM tkmProcEvent WHERE SessionId = {sid}"),
        ("Kernel and TaskMonitor warning signs in the logs",
         f"SELECT AppName, Message, COUNT(*) AS N FROM tkmLogs WHERE SessionId = {sid} AND ("
         "Message LIKE '%Out of memory%' OR Message LIKE '%oom-kill%' OR Message LIKE '%invoked oom-killer%' "
         "OR Message LIKE '%segfault at%' OR Message LIKE '%BUG:%' OR Message LIKE '%hung_task%' "
         "OR Message LIKE 'ProcEvent%') GROUP BY AppName, Message ORDER BY N DESC LIMIT 15"),
    ]
    for title, sql in checks:
        print(f"## {title}")
        emit(db.query(sql, limit), fmt, sys.stdout)
        print()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--db", help="SQLite file or postgresql:// URL (default: $TKM_DB, else TkmViewer's database)")
    ap.add_argument("--format", choices=["table", "csv", "tsv", "json"], default="table")
    ap.add_argument("--limit", type=int, default=500, help="most rows printed (default 500)")
    ap.add_argument("--timeout", type=float, default=30, help="seconds a query may run (default 30)")
    ap.add_argument("--out", help="write the result to this file instead of standard output")
    ap.add_argument("command", choices=["sessions", "schema", "sql", "summary"])
    ap.add_argument("arg", nargs="?")
    a = ap.parse_args()

    db = connect(a.db or os.environ.get("TKM_DB") or str(default_db()), a.timeout)
    out = open(a.out, "w", newline="") if a.out else sys.stdout
    try:
        if a.command == "sessions":
            sid = resolve_session(db, a.arg) if a.arg else None
            emit(with_hex_hash(db.query(sessions(db, sid), a.limit)), a.format, out)
        elif a.command == "schema":
            names = [a.arg] if a.arg else db.tables()
            if a.arg and a.arg.lower() not in [t.lower() for t in db.tables()]:
                sys.exit(f"tkm_query: no table {a.arg}")
            for t in names:
                out.write(f"{t}: " + ", ".join(f"{c} {ty}" for c, ty in db.columns(t)) + "\n")
        elif a.command == "sql":
            if not a.arg:
                sys.exit("tkm_query: sql needs a statement (or - to read it from stdin)")
            sql = sys.stdin.read() if a.arg == "-" else a.arg
            emit(db.query(sql, a.limit), a.format, out)
        elif a.command == "summary":
            if not a.arg:
                sys.exit("tkm_query: summary needs a session Id or hash (see: tkm_query.py sessions)")
            summary(db, resolve_session(db, a.arg), a.format, a.limit)
    finally:
        if a.out:
            out.close()


if __name__ == "__main__":
    main()
