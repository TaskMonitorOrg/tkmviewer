// Generates Rust types from the TaskMonitor protobuf schemas vendored from
// LibTaskMonitor v1.1.3 (proto/*.proto). Requires `protoc` on PATH or $PROTOC.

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
}
