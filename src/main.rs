// SPDX-License-Identifier: GPL-3.0-or-later

//! tkmviewer [--db <file.db>|postgresql://user@host[:port]/dbname] [[name@]host[:port]]
//!
//! Without a device argument the app shows its welcome screen: a new
//! connection, recent devices and the sessions of the last used database.
//! With one it connects right away.
//!
//! Log output goes to stderr through `env_logger`; set `RUST_LOG` (for
//! example `RUST_LOG=debug`) to change the level.

use tkmviewer::client::{DEFAULT_PORT, DeviceTarget};
use tkmviewer::store::DbTarget;
use tkmviewer::ui::TkmApp;

/// Parses the device argument of the command line.
///
/// # Arguments
/// * `s` - `[NAME@]HOST[:PORT]`; HOST may be an IPv6 address in brackets
///   (`[fe80::1]:3357`). A bare IPv6 address without brackets is taken as
///   the host with the default port.
///
/// # Returns
/// The target. NAME defaults to HOST and PORT to
/// [`DEFAULT_PORT`]; an unparsable port also falls back to the default.
fn parse_target(s: &str) -> DeviceTarget {
    let (name, rest) = match s.split_once('@') {
        Some((n, r)) => (n.to_string(), r),
        None => (String::new(), s),
    };
    // Accept host, host:port, [v6]:port.
    let (address, port) = if let Some(r) = rest.strip_prefix('[') {
        match r.split_once("]:") {
            Some((a, p)) => (a.to_string(), p.parse().unwrap_or(DEFAULT_PORT)),
            None => (r.trim_end_matches(']').to_string(), DEFAULT_PORT),
        }
    } else {
        match rest.rsplit_once(':') {
            Some((a, p)) if !a.contains(':') => (a.to_string(), p.parse().unwrap_or(DEFAULT_PORT)),
            _ => (rest.to_string(), DEFAULT_PORT),
        }
    };
    let name = if name.is_empty() { address.clone() } else { name };
    DeviceTarget { name, address, port }
}

/// Parses the arguments and runs the app until its window closes.
///
/// # Returns
/// The eframe result (window or renderer start-up errors).
fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let mut db: Option<DbTarget> = None;
    let mut target = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--db" | "-d" => db = args.next().map(|a| DbTarget::from_arg(&a)),
            "-h" | "--help" => {
                println!("usage: tkmviewer [--db FILE|postgresql://USER@HOST[:PORT]/DBNAME] [[NAME@]HOST[:PORT]]");
                println!("  Connects to a TaskMonitor device over TCP (default port {DEFAULT_PORT}),");
                println!("  shows data live and records every connection as a session in the");
                println!("  SQLite FILE or the PostgreSQL database (password from PGPASSWORD).");
                return Ok(());
            }
            _ => target = Some(parse_target(&a)),
        }
    }

    let options = tkmviewer::ui::platform::native_options();
    eframe::run_native(
        "TkmViewer",
        options,
        Box::new(move |cc| Ok(Box::new(TkmApp::new(cc, target, db)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        let t = parse_target("board@10.0.0.5:4000");
        assert_eq!((t.name.as_str(), t.address.as_str(), t.port), ("board", "10.0.0.5", 4000));
        let t = parse_target("10.0.0.5");
        assert_eq!((t.address.as_str(), t.port), ("10.0.0.5", DEFAULT_PORT));
        let t = parse_target("[fe80::1]:3357");
        assert_eq!(t.address, "fe80::1");
    }
}
