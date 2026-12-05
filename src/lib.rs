//! TkmViewer: live viewer and recorder for TaskMonitor devices.
//!
//! Layers, from the wire up:
//! - [`proto`]: types generated from the LibTaskMonitor .proto files
//! - [`wire`]: envelope framing and `Any` packing
//! - [`client`]: TCP session state machine (descriptor, CreateSession, lane timers)
//! - [`store`]: SQLite recorder and reader using the TkmReader schema
//! - [`model`]: in-memory time series and snapshots the UI draws from
//! - [`ui`]: the egui application

pub mod client;
pub mod hash;
pub mod model;
pub mod proto;
pub mod sample;
pub mod store;
pub mod ui;
pub mod wire;
