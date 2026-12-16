// SPDX-License-Identifier: GPL-3.0-or-later

//! TkmViewer: live viewer and recorder for TaskMonitor devices.
//!
//! Layers, from the wire up:
//! - [`proto`]: types generated from the LibTaskMonitor .proto files
//! - [`wire`]: envelope framing and `Any` packing
//! - [`client`]: TCP session state machine (descriptor, CreateSession, StartCollecting, streamed data)
//! - [`store`]: SQLite recorder and reader using the TkmReader schema
//! - [`model`]: in-memory time series and snapshots the UI draws from
//! - [`ui`]: the egui application
//!
//! Helpers used across layers: [`sample`] (decoded samples and their clocks)
//! and [`hash`] (the Jenkins hash TaskMonitor uses for ids).
//!
//! # Threads
//!
//! The network client and the SQLite writer each run on their own thread and
//! talk to the UI through channels; the UI thread never blocks on I/O.
//!
//! # Building these docs
//!
//! ```text
//! cargo doc --document-private-items --no-deps --open
//! ```
//!
//! Every item, private ones included, is documented; the lints below keep it
//! that way (`cargo clippy` reports anything left undocumented).
//!
//! # See also
//!
//! - TaskMonitor: <https://gitlab.com/taskmonitor/taskmonitor>
//! - LibTaskMonitor (protocol and schemas): <https://gitlab.com/taskmonitor/libtaskmonitor>

#![warn(missing_docs, clippy::missing_docs_in_private_items)]
// The docs are built with --document-private-items, so public items may link
// to private helpers.
#![allow(rustdoc::private_intra_doc_links)]

pub mod assistant;
pub mod client;
pub mod hash;
pub mod model;
pub mod proto;
pub mod sample;
pub mod store;
pub mod ui;
pub mod wire;
