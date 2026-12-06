// SPDX-License-Identifier: GPL-3.0-or-later

//! Connect to a device without the GUI, record for N seconds, print a summary.
//!
//! ```text
//! cargo run --example headless_record -- HOST[:PORT] SECONDS DB
//! ```
//!
//! DB is an SQLite file or a `postgresql://USER@HOST[:PORT]/DBNAME` URL
//! (password from `PGPASSWORD`).
//!
//! Defaults: `127.0.0.1`, port [`client::DEFAULT_PORT`], 8 seconds,
//! `headless.db`. After recording it reads the session back with
//! [`load_session`] to check the round trip.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tkmviewer::client::{self, ClientConfig, ClientEvent, DeviceTarget};
use tkmviewer::store::{DbTarget, Recorder, list_sessions, load_session};

/// Records, stops the client, then lists the sessions and counts the
/// samples read back.
///
/// # Panics
///
/// When the database cannot be opened, the port is not a number, or no
/// session was recorded.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (host, port) = match args.first().map(|s| s.rsplit_once(':')) {
        Some(Some((h, p))) => (h.to_string(), p.parse().unwrap()),
        Some(None) => (args[0].clone(), client::DEFAULT_PORT),
        None => ("127.0.0.1".into(), client::DEFAULT_PORT),
    };
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(8);
    let db = DbTarget::from_arg(args.get(2).map(String::as_str).unwrap_or("headless.db"));

    let rec = Arc::new(Recorder::open(&db).expect("open db"));
    let samples = Arc::new(AtomicU64::new(0));
    let (r, n) = (rec.clone(), samples.clone());
    let target = DeviceTarget { name: "headless".into(), address: host, port };
    let handle = client::spawn(
        ClientConfig { target, auto_reconnect: false, descriptor_id: "TkmViewer".into() },
        move |ev| match ev {
            ClientEvent::SessionStarted { info, lanes, target, started } => {
                println!("session {} cores={} libtkm={}", info.hash, info.core_count, info.libtkm_version);
                for l in &lanes {
                    println!("  lane {} every {:?}: {:?}", l.name, l.interval, l.sources);
                }
                r.begin_session(info, target, started);
            }
            ClientEvent::Sample(s) => {
                n.fetch_add(1, Ordering::Relaxed);
                r.sample(s);
            }
            ClientEvent::Disconnected { reason } => {
                println!("disconnected: {reason}");
                r.end_session(tkmviewer::sample::now_secs());
            }
            other => println!("{other:?}"),
        },
    );
    std::thread::sleep(Duration::from_secs(secs));
    handle.stop();
    std::thread::sleep(Duration::from_millis(300));
    drop(handle);
    drop(rec); // flush
    println!("samples received: {}", samples.load(Ordering::Relaxed));
    let sessions = list_sessions(&db).unwrap();
    let s = &sessions[0];
    println!("latest session in db: id={} hash={} name={} start={} end={}", s.id, s.hash, s.name, s.start, s.end);
    let mut by_kind = std::collections::BTreeMap::<String, usize>::new();
    load_session(&db, s.id, |smp| {
        let k = format!("{:?}", smp.payload).split('(').next().unwrap().to_string();
        *by_kind.entry(k).or_default() += 1;
    }, |_| {}).unwrap();
    println!("samples read back per kind: {by_kind:?}");
}
