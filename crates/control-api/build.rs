//! Generates the gRPC service and message types from `proto/aegis/v1/control.proto`.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto = "proto/aegis/v1/control.proto";
    println!("cargo:rerun-if-changed={proto}");

    tonic_prost_build::configure()
        .build_client(true)
        .build_server(true)
        .build_transport(true)
        .compile_protos(&[proto], &["proto"])?;

    Ok(())
}
