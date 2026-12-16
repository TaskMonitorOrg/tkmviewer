// SPDX-License-Identifier: GPL-3.0-or-later

//! The tools the assistant may call. All of them read; none can change the
//! database ([`crate::store::query_readonly`] enforces that in the database
//! itself).
//!
//! | Tool | Does |
//! | --- | --- |
//! | `list_sessions` | Lists the recorded sessions |
//! | `describe_schema` | Lists tables and columns of this database |
//! | `query_sql` | Runs one read-only statement, returns up to [`MAX_ROWS`] rows |
//! | `show_chart` | Draws a chart in the chat from a query |
//! | `show_logs` | Shows log entries in the chat from a query |
//! | `show_table` | Shows a result table in the chat |
//! | `read_skill` | Returns the text of a user skill |

use rusqlite::types::Value;
use serde_json::{Value as Json, json};

use super::skills::Loaded;
use super::{Block, ChartBlock, ChartSeries, LogLine, LogsBlock, TableBlock, ToolNote};
use crate::store::{self, DbTarget, QueryResult};

/// Rows `query_sql` and `show_table` return.
pub const MAX_ROWS: usize = 500;
/// Rows `show_chart` reads.
const MAX_CHART_ROWS: usize = 50_000;
/// Rows `show_logs` reads.
const MAX_LOG_ROWS: usize = 2_000;
/// Lines a chart draws at most.
const MAX_SERIES: usize = 16;
/// Longest tool result sent back to the model, in bytes.
const MAX_RESULT_BYTES: usize = 60_000;

/// What the tools work on.
#[derive(Clone)]
pub struct Context {
    /// The database the app reads.
    pub db: DbTarget,
    /// The user's skills, read at the start of the turn.
    pub skills: Vec<Loaded>,
}

/// What a tool call produced.
pub struct Output {
    /// Text for the model.
    pub content: String,
    /// The call failed.
    pub is_error: bool,
    /// Blocks for the chat: the folded call, then whatever it shows.
    pub blocks: Vec<Block>,
}

/// Tool definitions in the Messages API format.
///
/// `eager_input_streaming` streams large inputs as they are written; the
/// input is then validated here ([`run`]) instead of by the API.
pub fn definitions() -> Vec<Json> {
    let sql = json!({"type": "string", "description": "One read-only SQL statement (SELECT or WITH). Filter by SessionId."});
    let title = json!({"type": "string", "description": "Short title shown above it"});
    vec![
        json!({
            "name": "list_sessions",
            "description": "List the recorded sessions in the database: Id, name, device, core count, start and end (host epoch seconds, 0 = still open or not closed). Call this first unless the question's scope names the sessions.",
            "input_schema": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
        json!({
            "name": "describe_schema",
            "description": "List the tables of this database and their columns, as they really are (older databases lack newer columns).",
            "input_schema": {"type": "object", "properties": {}, "additionalProperties": false},
        }),
        json!({
            "name": "query_sql",
            "description": format!("Run one read-only SQL statement on the session database and get the rows back as tab-separated text (at most {MAX_ROWS} rows; aggregate and LIMIT instead of reading raw samples). SQLite or PostgreSQL syntax depending on the database named in the question's context; on PostgreSQL cast averages and divisions to float8."),
            "input_schema": {"type": "object", "properties": {"sql": sql}, "required": ["sql"], "additionalProperties": false},
        }),
        json!({
            "name": "show_chart",
            "description": "Draw a line chart in the chat from a query. Use it for anything that changes over time. The user sees the chart; you get a short summary of each line (min, max, last).",
            "input_schema": {"type": "object", "properties": {
                "sql": sql,
                "x": {"type": "string", "description": "Column for the x axis, usually SystemTime"},
                "y": {"type": "array", "items": {"type": "string"}, "description": "Columns to draw as lines"},
                "group": {"type": "string", "description": "Optional column whose values split the rows into one line each, for example Comm or CPUStatName"},
                "x_is_time": {"type": "boolean", "description": "x is Unix epoch seconds, drawn as clock times (default: true when x is SystemTime, ReceiveTime or a timestamp)"},
                "title": title,
                "unit": {"type": "string", "description": "Unit of the y values, for example kB, %, MiB"}
            }, "required": ["sql", "x", "y", "title"], "additionalProperties": false},
        }),
        json!({
            "name": "show_logs",
            "description": format!("Show log entries in the chat, drawn like the Logs tab (errors red, warnings yellow; a click jumps the viewer to that moment). The query must return SystemTime and Message, and should return Priority, AppName, PID, SystemTimeUsec and SessionId (MonotonicTime and ReceiveTime too, for jumping). At most {MAX_LOG_ROWS} rows. Do not repeat the lines in your answer."),
            "input_schema": {"type": "object", "properties": {"sql": sql, "title": title}, "required": ["sql", "title"], "additionalProperties": false},
        }),
        json!({
            "name": "show_table",
            "description": format!("Show a query result as a table in the chat, for rankings and lists the user should see (at most {MAX_ROWS} rows). Do not repeat the rows in your answer."),
            "input_schema": {"type": "object", "properties": {"sql": sql, "title": title}, "required": ["sql", "title"], "additionalProperties": false},
        }),
        json!({
            "name": "read_skill",
            "description": "Read the full text of one of the user's skills about the target device.",
            "input_schema": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"], "additionalProperties": false},
        }),
    ]
    .into_iter()
    .map(|mut t| {
        t["eager_input_streaming"] = json!(true);
        t
    })
    .collect()
}

/// Runs a tool.
///
/// # Arguments
/// * `name` - Tool name from the model.
/// * `input` - Its input; `None` when it was not valid JSON.
/// * `ctx` - Database and skills.
pub fn run(name: &str, input: Option<&Json>, ctx: &Context) -> Output {
    let Some(input) = input.filter(|i| i.is_object()) else {
        return fail(name, String::new(), "the tool input was not a valid JSON object; send it again".into());
    };
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).map(str::trim).unwrap_or("").to_string();
    let sql = s("sql");
    let res = match name {
        "list_sessions" => list_sessions(ctx),
        "describe_schema" => describe_schema(ctx),
        "query_sql" => query_sql(ctx, &sql),
        "show_chart" => show_chart(ctx, input, &sql),
        "show_logs" => show_logs(ctx, &sql, &s("title")),
        "show_table" => show_table(ctx, &sql, &s("title")),
        "read_skill" => read_skill(ctx, &s("name")),
        _ => Err(format!("unknown tool {name}")),
    };
    let shown = if sql.is_empty() { s("name") } else { sql.clone() };
    match res {
        Ok((content, extra)) => {
            let mut blocks = vec![Block::Tool(ToolNote { name: name.into(), input: shown, result: shorten(&content, 2000), error: false })];
            blocks.extend(extra);
            Output { content: shorten(&content, MAX_RESULT_BYTES), is_error: false, blocks }
        }
        Err(e) => fail(name, shown, e),
    }
}

/// An [`Output`] for a failed call.
fn fail(name: &str, input: String, e: String) -> Output {
    Output {
        content: e.clone(),
        is_error: true,
        blocks: vec![Block::Tool(ToolNote { name: name.into(), input, result: e, error: true })],
    }
}

/// A tool's text for the model and the blocks it shows.
type ToolResult = Result<(String, Vec<Block>), String>;

/// `list_sessions`.
fn list_sessions(ctx: &Context) -> ToolResult {
    let rows = store::list_sessions(&ctx.db).map_err(|e| e.to_string())?;
    let mut t = String::from("Id\tName\tDevice\tCores\tStart\tEnd\n");
    for r in rows.iter().rev() {
        t.push_str(&format!(
            "{}\t{}\t{} ({}:{})\t{}\t{} ({})\t{}\n",
            r.id,
            r.name,
            r.device_name,
            r.device_address,
            r.device_port,
            r.core_count,
            r.start,
            super::fmt_utc(r.start),
            if r.end == 0 { "0 (open)".to_string() } else { format!("{} ({})", r.end, super::fmt_utc(r.end)) }
        ));
    }
    t.push_str(&format!("({} sessions; times UTC)", rows.len()));
    Ok((t, Vec::new()))
}

/// `describe_schema`.
fn describe_schema(ctx: &Context) -> ToolResult {
    let sql = match ctx.db {
        DbTarget::Sqlite(_) => {
            "SELECT m.name, group_concat(p.name, ', ') FROM sqlite_master m JOIN pragma_table_info(m.name) p \
             WHERE m.type = 'table' AND m.name LIKE 'tkm%' GROUP BY m.name ORDER BY m.name"
        }
        DbTarget::Postgres(_) => {
            "SELECT table_name::text, string_agg(column_name::text, ', ' ORDER BY ordinal_position) \
             FROM information_schema.columns WHERE table_schema = current_schema() AND table_name LIKE 'tkm%' \
             GROUP BY table_name ORDER BY table_name"
        }
    };
    let r = store::query_readonly(&ctx.db, sql, 200).map_err(|e| e.to_string())?;
    let mut t = String::new();
    if matches!(ctx.db, DbTarget::Postgres(_)) {
        t.push_str("PostgreSQL folds unquoted names to lower case; write them unquoted.\n");
    }
    for row in &r.rows {
        t.push_str(&format!("{}({})\n", cell(&row[0]), cell(&row[1])));
    }
    Ok((t, Vec::new()))
}

/// `query_sql`.
fn query_sql(ctx: &Context, sql: &str) -> ToolResult {
    let r = query(ctx, sql, MAX_ROWS)?;
    Ok((as_text(&r), Vec::new()))
}

/// Runs a query, refusing an empty statement.
fn query(ctx: &Context, sql: &str, max: usize) -> Result<QueryResult, String> {
    if sql.is_empty() {
        return Err("sql is empty".into());
    }
    store::query_readonly(&ctx.db, sql, max).map_err(|e| format!("query failed: {e}"))
}

/// A result as tab-separated text with a row count line.
fn as_text(r: &QueryResult) -> String {
    let mut t = r.columns.join("\t");
    t.push('\n');
    for row in &r.rows {
        let line: Vec<String> = row.iter().map(cell).collect();
        t.push_str(&line.join("\t"));
        t.push('\n');
        if t.len() > MAX_RESULT_BYTES {
            t.push_str("(output cut: too long)\n");
            break;
        }
    }
    t.push_str(&format!(
        "({} rows{})",
        r.rows.len(),
        if r.truncated { ", more rows were not returned; aggregate or add LIMIT".to_string() } else { String::new() }
    ));
    t
}

/// A cell as text.
pub fn cell(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Integer(i) => i.to_string(),
        Value::Real(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{f:.0}")
            } else {
                format!("{f:.3}").trim_end_matches('0').to_string()
            }
        }
        Value::Text(s) => s.replace(['\t', '\n'], " "),
        Value::Blob(b) => format!("<{} bytes>", b.len()),
    }
}

/// A cell as a number.
fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Real(f) => Some(*f),
        Value::Text(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Index of a column, matched without regard to case.
fn col(r: &QueryResult, name: &str) -> Option<usize> {
    r.columns.iter().position(|c| c.eq_ignore_ascii_case(name))
}

/// `show_chart`.
fn show_chart(ctx: &Context, input: &Json, sql: &str) -> ToolResult {
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let x = s("x");
    let ys: Vec<String> = input
        .get("y")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if ys.is_empty() {
        return Err("y must name at least one column".into());
    }
    let r = query(ctx, sql, MAX_CHART_ROWS)?;
    let xi = col(&r, &x).ok_or_else(|| format!("x column {x} is not in the result ({})", r.columns.join(", ")))?;
    let yi: Vec<(usize, String)> = ys
        .iter()
        .map(|y| col(&r, y).map(|i| (i, r.columns[i].clone())).ok_or_else(|| format!("y column {y} is not in the result ({})", r.columns.join(", "))))
        .collect::<Result<_, _>>()?;
    let group = s("group");
    let gi = if group.is_empty() {
        None
    } else {
        Some(col(&r, &group).ok_or_else(|| format!("group column {group} is not in the result"))?)
    };
    let xl = r.columns[xi].to_ascii_lowercase();
    let x_epoch = input
        .get("x_is_time")
        .and_then(|v| v.as_bool())
        .unwrap_or(xl == "systemtime" || xl == "receivetime" || xl.contains("timestamp") || xl == "t" || xl == "time");

    let mut series: Vec<ChartSeries> = Vec::new();
    let mut dropped = 0usize;
    for row in &r.rows {
        let Some(xv) = num(&row[xi]) else { continue };
        for (i, yname) in &yi {
            let Some(yv) = num(&row[*i]) else { continue };
            let name = match gi {
                Some(g) if yi.len() == 1 => cell(&row[g]),
                Some(g) => format!("{} {yname}", cell(&row[g])),
                None => yname.clone(),
            };
            match series.iter().position(|s| s.name == name) {
                Some(k) => series[k].points.push([xv, yv]),
                None if series.len() < MAX_SERIES => series.push(ChartSeries { name, points: vec![[xv, yv]] }),
                None => dropped += 1,
            }
        }
    }
    if series.is_empty() {
        return Err(format!("the query returned no numeric points ({} rows)", r.rows.len()));
    }
    let mut summary = format!("Chart shown to the user: {} rows, {} lines.\n", r.rows.len(), series.len());
    for s in &mut series {
        s.points.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let (mn, mx) = s.points.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p[1]), b.max(p[1])));
        let last = s.points.last().map(|p| p[1]).unwrap_or(0.0);
        summary.push_str(&format!("- {}: {} points, min {mn}, max {mx}, last {last}\n", s.name, s.points.len()));
    }
    if dropped > 0 {
        summary.push_str(&format!("Only the first {MAX_SERIES} lines were drawn.\n"));
    }
    if r.truncated {
        summary.push_str(&format!("Only the first {MAX_CHART_ROWS} rows were read; bucket the time to draw the whole range.\n"));
    }
    let block = Block::Chart(ChartBlock {
        title: s("title"),
        unit: s("unit"),
        x_epoch,
        x_label: r.columns[xi].clone(),
        series,
        sql: sql.to_string(),
    });
    Ok((summary, vec![block]))
}

/// `show_logs`.
fn show_logs(ctx: &Context, sql: &str, title: &str) -> ToolResult {
    let r = query(ctx, sql, MAX_LOG_ROWS)?;
    let si = col(&r, "SystemTime").ok_or("the query must return SystemTime")?;
    let mi = col(&r, "Message").ok_or("the query must return Message")?;
    let get = |row: &Vec<Value>, name: &str| col(&r, name).and_then(|i| num(&row[i]));
    let rows: Vec<LogLine> = r
        .rows
        .iter()
        .map(|row| LogLine {
            session: get(row, "SessionId").map(|v| v as i64),
            system: num(&row[si]).unwrap_or(0.0) as u64,
            monotonic: get(row, "MonotonicTime").unwrap_or(0.0) as u64,
            receive: get(row, "ReceiveTime").unwrap_or(0.0) as u64,
            usec: get(row, "SystemTimeUsec").unwrap_or(0.0) as u64,
            priority: get(row, "Priority").map(|v| v as i32).unwrap_or(4),
            app: col(&r, "AppName").map(|i| cell(&row[i])).unwrap_or_default(),
            pid: get(row, "PID").unwrap_or(0.0) as i64,
            message: match &row[mi] {
                Value::Text(s) => s.clone(),
                v => cell(v),
            },
        })
        .collect();
    let n = rows.len();
    let errors = rows.iter().filter(|l| l.priority <= 1).count();
    let mut t = format!("{n} log entries shown to the user ({errors} errors or fatal).");
    if r.truncated {
        t.push_str(&format!(" Only the first {MAX_LOG_ROWS} were shown."));
    }
    let block = Block::Logs(LogsBlock { title: title.to_string(), rows, sql: sql.to_string() });
    Ok((t, vec![block]))
}

/// `show_table`.
fn show_table(ctx: &Context, sql: &str, title: &str) -> ToolResult {
    let r = query(ctx, sql, MAX_ROWS)?;
    let rows: Vec<Vec<String>> = r.rows.iter().map(|row| row.iter().map(cell).collect()).collect();
    let mut t = format!("Table shown to the user ({} rows). Its contents:\n", rows.len());
    t.push_str(&as_text(&r));
    let block = Block::Table(TableBlock { title: title.to_string(), columns: r.columns.clone(), rows, sql: sql.to_string() });
    Ok((t, vec![block]))
}

/// `read_skill`.
fn read_skill(ctx: &Context, name: &str) -> ToolResult {
    let s = ctx
        .skills
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("no skill named {name}; the skills are: {}", ctx.skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")))?;
    match &s.text {
        Ok(t) => Ok((t.clone(), Vec::new())),
        Err(e) => Err(e.clone()),
    }
}

/// `s` cut to at most `max` bytes, on a character boundary.
pub fn shorten(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database with one session, memory samples and two log entries.
    fn db() -> (tempdir::Dir, Context) {
        let dir = tempdir::Dir::new();
        let path = dir.0.join("t.db");
        let c = store::open_rw(&path).unwrap();
        c.execute_batch(
            "INSERT INTO tkmDevices VALUES (1,'h','dev','10.0.0.2',3357);
             INSERT INTO tkmSessions VALUES (1,'s1','abc',4,1000,2000,1);
             INSERT INTO tkmLogs (SystemTime,MonotonicTime,ReceiveTime,AppName,PID,CPID,ContextId,Priority,Message,SystemTimeUsec,MonotonicTimeUsec,SessionId)
               VALUES (1100,50,1100,'kernel',0,0,'0',1,'Out of memory: Killed process 42 (app)',1100000123,0,1),
                      (1101,51,1101,'taskmonitor',7,7,'0',5,'proc.event[exit]: process_pid=42 process_tgid=42 exit_code=9',0,0,1);",
        )
        .unwrap();
        for (t, rss) in [(1000, 100), (1010, 200), (1020, 300)] {
            for (comm, k) in [("app", 1), ("srv", 2)] {
                c.execute(
                    "INSERT INTO tkmProcInfo (SystemTime,MonotonicTime,ReceiveTime,Comm,PID,PPID,CPID,ContextId,ContextName,CpuTime,CpuPercent,MemRSS,MemPSS,FDCount,SessionId)
                     VALUES (?1,0,?1,?2,?3,1,?3,'0','root',0,5,?4,?4,3,1)",
                    rusqlite::params![t, comm, k, rss * k],
                )
                .unwrap();
            }
        }
        let ctx = Context { db: DbTarget::Sqlite(path), skills: Vec::new() };
        (dir, ctx)
    }

    /// Minimal temporary folder, removed on drop.
    mod tempdir {
        /// The folder.
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            /// Creates a fresh folder under the system temp folder.
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!("tkm-tools-{}-{:?}", std::process::id(), std::thread::current().id()));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn query_sql_returns_rows_and_refuses_writes() {
        let (_d, ctx) = db();
        let out = run("query_sql", Some(&json!({"sql": "SELECT Comm, MAX(MemRSS) FROM tkmProcInfo WHERE SessionId = 1 GROUP BY Comm ORDER BY 2 DESC"})), &ctx);
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("srv\t600"), "{}", out.content);
        for sql in ["DELETE FROM tkmLogs", "SELECT 1; DELETE FROM tkmLogs", "DROP TABLE tkmLogs", "ATTACH DATABASE 'x.db' AS x"] {
            let out = run("query_sql", Some(&json!({ "sql": sql })), &ctx);
            assert!(out.is_error, "{sql} was allowed: {}", out.content);
        }
        let n = run("query_sql", Some(&json!({"sql": "SELECT COUNT(*) FROM tkmLogs"})), &ctx);
        assert!(n.content.contains("\n2\n"), "{}", n.content);
    }

    #[test]
    fn show_chart_groups_lines() {
        let (_d, ctx) = db();
        let out = run(
            "show_chart",
            Some(&json!({"sql": "SELECT SystemTime, Comm, MemRSS FROM tkmProcInfo WHERE SessionId = 1", "x": "SystemTime", "y": ["memrss"], "group": "Comm", "title": "RSS", "unit": "kB"})),
            &ctx,
        );
        assert!(!out.is_error, "{}", out.content);
        let Some(Block::Chart(c)) = out.blocks.get(1) else { panic!("no chart") };
        assert!(c.x_epoch);
        assert_eq!(c.series.len(), 2);
        assert_eq!(c.series[1].points, vec![[1000.0, 200.0], [1010.0, 400.0], [1020.0, 600.0]]);
    }

    #[test]
    fn show_logs_reads_levels_and_times() {
        let (_d, ctx) = db();
        let out = run(
            "show_logs",
            Some(&json!({"sql": "SELECT * FROM tkmLogs WHERE SessionId = 1 ORDER BY SystemTime", "title": "OOM"})),
            &ctx,
        );
        assert!(!out.is_error, "{}", out.content);
        let Some(Block::Logs(l)) = out.blocks.get(1) else { panic!("no logs") };
        assert_eq!(l.rows.len(), 2);
        assert_eq!(l.rows[0].priority, 1);
        assert_eq!(l.rows[0].session, Some(1));
        assert_eq!(l.rows[0].monotonic, 50);
        assert!(out.content.contains("1 errors"));
    }

    #[test]
    fn bad_input_and_unknown_tools_are_errors() {
        let (_d, ctx) = db();
        assert!(run("query_sql", None, &ctx).is_error);
        assert!(run("query_sql", Some(&json!({"sql": ""})), &ctx).is_error);
        assert!(run("nope", Some(&json!({})), &ctx).is_error);
        assert!(!run("list_sessions", Some(&json!({})), &ctx).is_error);
        assert!(run("describe_schema", Some(&json!({})), &ctx).content.contains("tkmLogs("));
    }
}
