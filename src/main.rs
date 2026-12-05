//! tkmviewer [--db <file.db>] [[name@]host[:port]]
//!
//! Without a device argument the app opens the connect dialog (or the last
//! device). With one it connects right away.

use std::path::PathBuf;

use tkmviewer::client::{DEFAULT_PORT, DeviceTarget};
use tkmviewer::ui::TkmApp;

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

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let mut db: Option<PathBuf> = None;
    let mut target = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--db" | "-d" => db = args.next().map(PathBuf::from),
            "-h" | "--help" => {
                println!("usage: tkmviewer [--db FILE] [[NAME@]HOST[:PORT]]");
                println!("  Connects to a TaskMonitor device over TCP (default port {DEFAULT_PORT}),");
                println!("  shows data live and records every connection as a session in FILE.");
                return Ok(());
            }
            _ => target = Some(parse_target(&a)),
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TkmViewer")
            .with_inner_size([1360.0, 880.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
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
