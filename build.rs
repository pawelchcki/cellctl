fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(feature = "advanced-telemetry-sink")]
    compile_otlp_protos();
}

// `otlp`-gated: compile vendored .proto under `proto/` into prost types via
// `protox` (pure-Rust, no host `protoc` dependency). The generated tree is
// stitched into `src/telemetry/proto.rs` through prost-build's `include_file`.
#[cfg(feature = "advanced-telemetry-sink")]
fn compile_otlp_protos() {
    let proto_root = "proto";
    let files = [
        "opentelemetry/proto/common/v1/common.proto",
        "opentelemetry/proto/resource/v1/resource.proto",
        "opentelemetry/proto/metrics/v1/metrics.proto",
        "opentelemetry/proto/collector/metrics/v1/metrics_service.proto",
    ];

    // `rerun-if-changed` on a directory only watches that dir's mtime, not
    // files in subdirs. The .proto files live several levels deep, so emit
    // one directive per file — otherwise editing a vendored schema won't
    // trigger codegen.
    for f in &files {
        println!("cargo:rerun-if-changed={proto_root}/{f}");
    }

    let mut compiler = protox::Compiler::new([proto_root]).expect("protox: open include path");
    for f in &files {
        compiler
            .open_file(f)
            .unwrap_or_else(|e| panic!("protox: open {f}: {e}"));
    }
    let fds = compiler.file_descriptor_set();

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR set by cargo");
    prost_build::Config::new()
        .out_dir(&out_dir)
        .include_file("_includes.rs")
        .compile_fds(fds)
        .expect("prost-build: compile FDS");
}
