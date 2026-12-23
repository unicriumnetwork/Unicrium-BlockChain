// Derived from Malachite (https://github.com/circlefin/malachite, commit 8ee5d998), Copyright Circle Internet Group, Inc.,
// licensed under Apache-2.0 (third_party/malachite/LICENSE). Modified by Unicrium (2025-2026).

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let protos = &[
        "proto/consensus.proto",
        "proto/sync.proto",
        "proto/liveness.proto",
    ];

    for proto in protos {
        println!("cargo:rerun-if-changed={proto}");
    }

    let fds = protox::compile(protos, ["proto"])?;

    let mut config = prost_build::Config::new();
    config.enable_type_names();
    config.bytes(["."]);

    config.compile_fds(fds)?;

    Ok(())
}
