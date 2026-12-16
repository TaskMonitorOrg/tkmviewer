// SPDX-License-Identifier: GPL-3.0-or-later

//! PostgreSQL side of [`crate::store`]: the same tables TkmCollector's
//! `PQDatabase` creates, so the viewer and the collector can share one
//! server.
//!
//! The schema is [`super::CREATE_TABLES`] with PostgreSQL types, as
//! TkmCollector's `Query::createTables` (PostgreSQL branch) writes it:
//! `SERIAL` ids, `BIGINT` counters and timestamps, and `INTEGER` for the
//! port, disk major/minor and the foreign keys (see [`create_tables`]).
//! Names are unquoted, so PostgreSQL folds them to lower case exactly as it
//! does for the collector's statements.
//!
//! Values travel as [`Value`]s (the SQLite value type the rest of the store
//! uses) and are converted to whatever type the server reports for each
//! column or parameter, so tables created by another tool with slightly
//! different integer widths still work.
//!
//! # See also
//! - TkmCollector (C++ reference): <https://gitlab.com/taskmonitor/tkm-collector>
//! - postgres crate: <https://docs.rs/postgres>

use std::collections::HashMap;
use std::time::Duration;

use postgres::binary_copy::BinaryCopyInWriter;
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{ToSql, Type};
use postgres::{Client, GenericClient, NoTls, Row};
use rusqlite::types::Value;

use super::{Error, PgConfig, Result, SessionRow, Table};

/// Longest wait for the server to accept a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Opens a connection (plain TCP, no TLS).
///
/// # Arguments
/// * `cfg` - Server, database and credentials.
///
/// # Errors
/// Connection or authentication errors from the server.
pub fn connect(cfg: &PgConfig) -> Result<Client> {
    let mut c = postgres::Config::new();
    c.host(&cfg.host)
        .port(cfg.port)
        .dbname(&cfg.dbname)
        .user(&cfg.user)
        .application_name("TkmViewer")
        .connect_timeout(CONNECT_TIMEOUT)
        .keepalives(true);
    if !cfg.password.is_empty() {
        c.password(&cfg.password);
    }
    Ok(c.connect(NoTls)?)
}

/// Columns TkmCollector declares `INTEGER` in PostgreSQL; every other
/// integer column is `BIGINT`.
const INT4_COLUMNS: &[&str] = &["Port", "Device", "SessionId", "Major", "Minor"];

/// `CREATE TABLE` statements for PostgreSQL, derived from the SQLite ones.
///
/// `Id INTEGER PRIMARY KEY` becomes `Id SERIAL PRIMARY KEY`, and integer
/// columns become `BIGINT` except [`INT4_COLUMNS`]; `TEXT` and `REAL` stay.
/// This matches TkmCollector's PostgreSQL schema (its `tkmSysProcVMStat`
/// alone declares `SessionId BIGINT`, which makes no difference to either
/// tool).
pub fn create_tables() -> String {
    super::CREATE_TABLES
        .split(", ")
        .map(|part| {
            if let Some(name) = part.strip_suffix(" INTEGER PRIMARY KEY") {
                format!("{name} SERIAL PRIMARY KEY")
            } else if let Some(def) = part.strip_suffix(" INTEGER NOT NULL") {
                let name = def.rsplit(['(', ' ']).next().unwrap_or(def);
                if INT4_COLUMNS.contains(&name) { part.to_string() } else { format!("{def} BIGINT NOT NULL") }
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Opens a connection and creates any missing tables.
///
/// # Errors
/// Connection errors, or errors from the `CREATE TABLE` statements.
pub fn open_rw(cfg: &PgConfig) -> Result<Client> {
    let mut c = connect(cfg)?;
    c.batch_execute(&create_tables())?;
    // Tables from older TkmReader 2.0.0 betas lack the later columns.
    for (table, column) in super::ADDED_COLUMNS {
        c.batch_execute(&format!("ALTER TABLE {table} ADD COLUMN IF NOT EXISTS {column} BIGINT NOT NULL DEFAULT 0;"))?;
    }
    Ok(c)
}

/// Drops every TkmReader table and creates them again, empty, in one
/// transaction.
///
/// # Arguments
/// * `cfg` - Server.
/// * `drop` - `DROP TABLE` statements for every table, children first.
///
/// # Errors
/// Connection or server errors; nothing is changed then.
pub fn reinit(cfg: &PgConfig, drop: &str) -> Result<()> {
    let mut c = connect(cfg)?;
    let mut tx = c.transaction()?;
    tx.batch_execute(drop)?;
    tx.batch_execute(&create_tables())?;
    tx.commit()?;
    Ok(())
}

/// Converts a value to the PostgreSQL type `ty` for binding.
///
/// Integers are clamped to the range of narrower integer types.
///
/// # Errors
/// When `ty` is not an integer, real or text type.
fn param(v: &Value, ty: &Type) -> Result<Box<dyn ToSql + Sync>> {
    let int = |v: &Value| match v {
        Value::Integer(n) => Some(*n),
        Value::Real(f) => Some(*f as i64),
        Value::Text(s) => s.parse().ok(),
        _ => None,
    };
    let real = |v: &Value| match v {
        Value::Integer(n) => Some(*n as f64),
        Value::Real(f) => Some(*f),
        Value::Text(s) => s.parse().ok(),
        _ => None,
    };
    Ok(match *ty {
        Type::INT2 => Box::new(int(v).map(|n| n.clamp(i16::MIN as i64, i16::MAX as i64) as i16)),
        Type::INT4 => Box::new(int(v).map(|n| n.clamp(i32::MIN as i64, i32::MAX as i64) as i32)),
        Type::INT8 => Box::new(int(v)),
        Type::FLOAT4 => Box::new(real(v).map(|f| f as f32)),
        Type::FLOAT8 => Box::new(real(v)),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => Box::new(match v {
            Value::Text(s) => Some(s.clone()),
            Value::Integer(n) => Some(n.to_string()),
            Value::Real(f) => Some(f.to_string()),
            _ => None,
        }),
        _ => return Err(Error::Other(format!("unsupported PostgreSQL column type {ty}"))),
    })
}

/// Binds `vals` to the parameter types of a prepared statement.
fn params(vals: &[Value], types: &[Type]) -> Result<Vec<Box<dyn ToSql + Sync>>> {
    vals.iter().zip(types).map(|(v, t)| param(v, t)).collect()
}

/// Borrows boxed parameters the way the postgres calls take them.
fn refs(p: &[Box<dyn ToSql + Sync>]) -> Vec<&(dyn ToSql + Sync)> {
    p.iter().map(|b| b.as_ref()).collect()
}

/// Runs a statement with values converted to its parameter types.
fn exec(c: &mut impl GenericClient, sql: &str, vals: &[Value]) -> Result<u64> {
    let st = c.prepare(sql)?;
    let p = params(vals, st.params())?;
    Ok(c.execute(&st, &refs(&p))?)
}

/// Runs a query with values converted to its parameter types.
fn query(c: &mut impl GenericClient, sql: &str, vals: &[Value]) -> Result<Vec<Row>> {
    let st = c.prepare(sql)?;
    let p = params(vals, st.params())?;
    Ok(c.query(&st, &refs(&p))?)
}

/// Reads column `k` of a row as a [`Value`] (NULL and unknown types as NULL).
fn value(row: &Row, k: usize) -> Value {
    let ty = row.columns()[k].type_();
    let v = match *ty {
        Type::INT2 => row.try_get::<_, Option<i16>>(k).ok().flatten().map(|n| Value::Integer(n.into())),
        Type::INT4 => row.try_get::<_, Option<i32>>(k).ok().flatten().map(|n| Value::Integer(n.into())),
        Type::INT8 => row.try_get::<_, Option<i64>>(k).ok().flatten().map(Value::Integer),
        Type::FLOAT4 => row.try_get::<_, Option<f32>>(k).ok().flatten().map(|f| Value::Real(f.into())),
        Type::FLOAT8 => row.try_get::<_, Option<f64>>(k).ok().flatten().map(Value::Real),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => row.try_get::<_, Option<String>>(k).ok().flatten().map(Value::Text),
        Type::BOOL => row.try_get::<_, Option<bool>>(k).ok().flatten().map(|b| Value::Integer(b.into())),
        _ => None,
    };
    v.unwrap_or(Value::Null)
}

/// Every column of a row as [`Value`]s.
fn values(row: &Row) -> Vec<Value> {
    (0..row.len()).map(|k| value(row, k)).collect()
}

/// PostgreSQL side of [`super::query_readonly`]: one statement in a
/// `READ ONLY` transaction with a [`super::QUERY_TIMEOUT`] statement timeout.
///
/// # Errors
/// Connection, syntax or permission errors, writes, and timeouts.
pub fn query_readonly(cfg: &PgConfig, sql: &str, max_rows: usize) -> Result<super::QueryResult> {
    let mut c = connect(cfg)?;
    let mut tx = c.build_transaction().read_only(true).start()?;
    tx.batch_execute(&format!("SET LOCAL statement_timeout = {}", super::QUERY_TIMEOUT.as_millis()))?;
    let st = tx.prepare(sql.trim().trim_end_matches(';'))?;
    let columns = st.columns().iter().map(|c| c.name().to_string()).collect();
    let rows = tx.query(&st, &[])?;
    let truncated = rows.len() > max_rows;
    let rows = rows.iter().take(max_rows).map(values).collect();
    tx.rollback()?;
    Ok(super::QueryResult { columns, rows, truncated })
}

/// Inserts or renames the device and starts a session, in one transaction.
///
/// Mirrors the SQLite recorder and TkmCollector: an older session with the
/// same hash is removed first (its samples go with it, `ON DELETE CASCADE`).
///
/// # Returns
/// `tkmSessions.Id` of the new session.
///
/// # Errors
/// Server errors; nothing is written then.
pub fn begin_session(c: &mut Client, dev: [Value; 4], sess: [Value; 4]) -> Result<i64> {
    let mut tx = c.transaction()?;
    let [hash, name, address, port] = dev;
    let found = query(&mut tx, "SELECT Id FROM tkmDevices WHERE Hash = $1 LIMIT 1", std::slice::from_ref(&hash))?;
    let dev_id = match found.first().map(|r| value(r, 0)) {
        Some(Value::Integer(id)) => {
            exec(&mut tx, "UPDATE tkmDevices SET Name = $1 WHERE Id = $2", &[name, Value::Integer(id)])?;
            id
        }
        _ => {
            let r = query(
                &mut tx,
                "INSERT INTO tkmDevices (Hash,Name,Address,Port) VALUES ($1,$2,$3,$4) RETURNING Id",
                &[hash, name, address, port],
            )?;
            int_of(&r, "device id")?
        }
    };
    let [shash, sname, cores, started] = sess;
    exec(&mut tx, "DELETE FROM tkmSessions WHERE Hash = $1", std::slice::from_ref(&shash))?;
    let r = query(
        &mut tx,
        "INSERT INTO tkmSessions (Hash,Name,CoreCount,StartTimestamp,EndTimestamp,Device) VALUES ($1,$2,$3,$4,0,$5) RETURNING Id",
        &[shash, sname, cores, started, Value::Integer(dev_id)],
    )?;
    let id = int_of(&r, "session id")?;
    tx.commit()?;
    Ok(id)
}

/// The integer in the first column of the first row.
fn int_of(rows: &[Row], what: &str) -> Result<i64> {
    match rows.first().map(|r| value(r, 0)) {
        Some(Value::Integer(n)) => Ok(n),
        _ => Err(Error::Other(format!("server returned no {what}"))),
    }
}

/// Sets `EndTimestamp` of a session.
///
/// # Errors
/// Server errors.
pub fn end_session(c: &mut Client, id: i64, ended: i64) -> Result<()> {
    exec(c, "UPDATE tkmSessions SET EndTimestamp = $1 WHERE Id = $2", &[Value::Integer(ended), Value::Integer(id)])?;
    Ok(())
}

/// Writes rows with `COPY ... FROM STDIN BINARY`, one copy per table, in
/// one transaction.
///
/// # Arguments
/// * `c` - Connection.
/// * `types` - Column types per table (time columns, data columns,
///   `SessionId`), filled on first use from the server.
/// * `batch` - Full rows per table, in that column order.
///
/// # Returns
/// Number of rows written.
///
/// # Errors
/// Server errors; the whole batch is rolled back then.
pub fn write_rows(c: &mut Client, types: &mut HashMap<&'static str, Vec<Type>>, batch: &[(Table, Vec<Vec<Value>>)]) -> Result<u64> {
    let mut tx = c.transaction()?;
    let mut n = 0u64;
    for (table, rows) in batch {
        if rows.is_empty() {
            continue;
        }
        let cols = format!("SystemTime,MonotonicTime,ReceiveTime,{},SessionId", table.columns().join(","));
        if !types.contains_key(table.name()) {
            let marks: Vec<String> = (1..=table.columns().len() + 4).map(|k| format!("${k}")).collect();
            let st = tx.prepare(&format!("INSERT INTO {} ({cols}) VALUES ({})", table.name(), marks.join(",")))?;
            types.insert(table.name(), st.params().to_vec());
        }
        let ty = &types[table.name()];
        let w = tx.copy_in(&format!("COPY {} ({cols}) FROM STDIN BINARY", table.name()))?;
        let mut w = BinaryCopyInWriter::new(w, ty);
        for row in rows {
            let p = params(row, ty)?;
            w.write(&refs(&p))?;
        }
        n += w.finish()?;
    }
    tx.commit()?;
    Ok(n)
}

/// Lists the sessions on the server, newest first.
///
/// # Errors
/// Connection or query errors, e.g. a database without the schema.
pub fn list_sessions(cfg: &PgConfig) -> Result<Vec<SessionRow>> {
    let mut c = connect(cfg)?;
    let rows = c.query(super::LIST_SESSIONS_SQL, &[])?;
    Ok(rows.iter().map(|r| SessionRow::from_values(&values(r))).collect())
}

/// Deletes a session and its samples, in one transaction.
///
/// # Errors
/// Connection or server errors; nothing is deleted then.
pub fn delete_session(cfg: &PgConfig, id: i64) -> Result<()> {
    // Creates tables a database from an older reader lacks (tkmLogs).
    let mut c = open_rw(cfg)?;
    let mut tx = c.transaction()?;
    for t in Table::ALL {
        exec(&mut tx, &format!("DELETE FROM {} WHERE SessionId = $1", t.name()), &[Value::Integer(id)])?;
    }
    exec(&mut tx, "DELETE FROM tkmSessions WHERE Id = $1", &[Value::Integer(id)])?;
    tx.commit()?;
    Ok(())
}

/// Lower-case names of the columns a table has, empty if it is missing.
fn existing_columns(c: &mut Client, table: &str) -> Result<std::collections::HashSet<String>> {
    let rows = c.query(
        "SELECT column_name::text FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = $1",
        &[&table.to_lowercase()],
    )?;
    Ok(rows.iter().filter_map(|r| r.try_get::<_, String>(0).ok()).collect())
}

/// Streams every row of one session, table by table.
///
/// # Arguments
/// * `cfg` - Server.
/// * `id` - `tkmSessions.Id`.
/// * `row` - Called with each table and the row's values: the three time
///   columns, then [`Table::columns`] (NULL where the table lacks one);
///   called with `None` after the last row of a table.
/// * `progress` - Called with each table before it is read.
///
/// # Errors
/// Connection or query errors.
pub fn load_session(
    cfg: &PgConfig,
    id: i64,
    mut row: impl FnMut(Table, Option<Vec<Value>>),
    mut progress: impl FnMut(Table),
) -> Result<()> {
    let mut c = connect(cfg)?;
    for table in Table::ALL {
        progress(table);
        let have = existing_columns(&mut c, table.name())?;
        if have.is_empty() {
            continue;
        }
        let select: Vec<String> = table
            .columns()
            .iter()
            .map(|col| if have.contains(&col.to_lowercase()) { col.to_string() } else { "NULL".into() })
            .collect();
        let sql = format!(
            "SELECT SystemTime, MonotonicTime, ReceiveTime, {} FROM {} WHERE SessionId = $1 ORDER BY Id",
            select.join(","),
            table.name()
        );
        let st = c.prepare(&sql)?;
        let p = params(&[Value::Integer(id)], st.params())?;
        let mut it = c.query_raw(&st, p.iter().map(|b| b.as_ref()))?;
        while let Some(r) = it.next()? {
            row(table, Some(values(&r)));
        }
        row(table, None);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_tables_uses_collector_types() {
        let sql = create_tables();
        assert!(!sql.contains("INTEGER PRIMARY KEY"));
        assert!(sql.contains("CREATE TABLE IF NOT EXISTS tkmDevices (Id SERIAL PRIMARY KEY, Hash TEXT NOT NULL, Name TEXT NOT NULL, Address TEXT NOT NULL, Port INTEGER NOT NULL);"));
        assert!(sql.contains("CoreCount BIGINT NOT NULL, StartTimestamp BIGINT NOT NULL, EndTimestamp BIGINT NOT NULL, Device INTEGER NOT NULL,"));
        assert!(sql.contains("ReceiveTime BIGINT NOT NULL, Major INTEGER NOT NULL, Minor INTEGER NOT NULL, Name TEXT NOT NULL, ReadsCompleted BIGINT NOT NULL"));
        assert!(sql.contains("CPUSomeAvg10 REAL NOT NULL"));
        assert!(sql.contains("CREATE TABLE IF NOT EXISTS tkmLogs (Id SERIAL PRIMARY KEY, SystemTime BIGINT NOT NULL, MonotonicTime BIGINT NOT NULL, ReceiveTime BIGINT NOT NULL, AppName TEXT NOT NULL, PID BIGINT NOT NULL, CPID BIGINT NOT NULL, ContextId TEXT NOT NULL, Priority BIGINT NOT NULL, Message TEXT NOT NULL, SystemTimeUsec BIGINT NOT NULL, MonotonicTimeUsec BIGINT NOT NULL, SessionId INTEGER NOT NULL,"));
        assert_eq!(sql.matches("SERIAL PRIMARY KEY").count(), 14);
        assert_eq!(sql.matches("SessionId INTEGER NOT NULL").count(), 12);
    }
}
