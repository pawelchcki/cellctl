fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    // The integration test binaries under `tests/` link against
    // libubus / libubox via the `ubus-testkit::LibuboxClient` arm.
    // ubus/libubox-sys/build.rs would normally embed the rpath via
    // `cargo:rustc-link-arg=-Wl,-rpath,...`, but that directive only
    // applies to the crate that emits it — not downstream test
    // binaries owned by `cellctl`. Re-emit the rpath here when the
    // `.dep/bin/` artifacts are present so tests can `dlopen` the
    // bullseye-built libubox/libubus without `LD_LIBRARY_PATH`.
    embed_libubox_rpath();

    #[cfg(feature = "advanced-telemetry-sink")]
    compile_otlp_protos();
}

fn embed_libubox_rpath() {
    let manifest_dir =
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR set by cargo");
    let dep_bin = std::path::Path::new(&manifest_dir).join(".dep/bin");
    println!("cargo:rerun-if-changed={}", dep_bin.display());
    if dep_bin.join("libubus.so").is_file() && dep_bin.join("libubox.so").is_file() {
        // Only the test binaries need this — the production
        // `aarch64-unknown-linux-none` bin never loads .dep/bin/ libs
        // and uses `rust-lld` directly, which rejects the `-Wl,...`
        // gcc-driver flag spelling. `rustc-link-arg-tests` scopes
        // the rpath to integration test artifacts.
        println!(
            "cargo:rustc-link-arg-tests=-Wl,-rpath,{}",
            dep_bin.display()
        );
    }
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
