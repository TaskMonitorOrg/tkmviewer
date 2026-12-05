//! Build script.
//!
//! Generates Rust types from the TaskMonitor protobuf schemas vendored from
//! LibTaskMonitor v1.1.3 (`proto/*.proto`) with prost-build; they land in
//! `$OUT_DIR` and are included by `src/proto.rs`. Requires `protoc` on `PATH`
//! or in `$PROTOC`. On Windows it also embeds `assets/icon/tkmviewer.ico`
//! in the executable with winresource.
//!
//! See also: <https://docs.rs/prost-build>, <https://docs.rs/winresource>.

/// Compiles the `.proto` files and, for Windows targets, the icon resource.
///
/// # Panics
///
/// When `protoc` is missing or a schema does not compile, and when the
/// Windows resource cannot be compiled.
fn main() {
    let protos = [
        "proto/Envelope.proto",
        "proto/Collector.proto",
        "proto/Monitor.proto",
        "proto/Control.proto",
    ];
    for p in &protos {
        println!("cargo:rerun-if-changed={p}");
    }
    let mut cfg = prost_build::Config::new();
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
