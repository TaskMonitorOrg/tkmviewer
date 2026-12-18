// SPDX-License-Identifier: GPL-3.0-or-later

//! Build script.
//!
//! Generates Rust types from the TaskMonitor protobuf schemas vendored from
//! LibTaskMonitor v1.5.0 (`proto/*.proto`) with prost-build; they land in
//! `$OUT_DIR` and are included by `src/proto.rs`. `protoc` comes from
//! `$PROTOC` when set, else from the protoc-bin-vendored crate, so no
//! separate install is needed (also inside the offline Flatpak build). On
//! Windows it also embeds `assets/icon/tkmviewer.ico` in the executable with
//! winresource.
//!
//! See also: <https://docs.rs/prost-build>, <https://docs.rs/protoc-bin-vendored>,
//! <https://docs.rs/winresource>.

/// Compiles the `.proto` files and, for Windows targets, the icon resource.
///
/// # Panics
///
/// When no `protoc` is available for the build host (set `$PROTOC`), when a
/// schema does not compile, and when the
/// Windows resource cannot be compiled.
fn main() {
    let protos = [
        "proto/Envelope.proto",
        "proto/Collector.proto",
        "proto/Monitor.proto",
        "proto/Logger.proto",
        "proto/Types.proto",
    ];
    for p in &protos {
        println!("cargo:rerun-if-changed={p}");
    }
    println!("cargo:rerun-if-env-changed=PROTOC");
    let mut cfg = prost_build::Config::new();
    if std::env::var_os("PROTOC").is_none() {
        let protoc = protoc_bin_vendored::protoc_bin_path().expect("no vendored protoc for this host; set PROTOC");
        cfg.protoc_executable(protoc);
    }
    // google.protobuf.Any maps to prost_types::Any by default.
    cfg.compile_protos(&protos, &["proto/"])
        .expect("failed to compile TaskMonitor .proto files (is protoc installed?)");

    // Application icon shown by Explorer, the taskbar and Alt+Tab.
    println!("cargo:rerun-if-changed=assets/icon/tkmviewer.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon/tkmviewer.ico");
        res.set("ProductName", "TkmViewer");
        res.set("FileDescription", "TkmViewer");
        res.compile().expect("failed to embed the Windows icon resource");
    }
}
