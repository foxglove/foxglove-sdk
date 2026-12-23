fn main() -> Result<(), Box<dyn std::error::Error>> {
    let custom = "../../../python/foxglove-sdk-examples/capnproto";
    let standard = "../../../schemas/capnp/foxglove";
    println!("cargo:rerun-if-changed={custom}/telemetry.capnp");
    println!("cargo:rerun-if-changed={custom}/sensor.capnp");
    println!("cargo:rerun-if-changed={standard}");

    capnpc::CompilerCommand::new()
        .src_prefix(custom)
        .src_prefix(standard)
        .file(format!("{custom}/telemetry.capnp"))
        .file(format!("{custom}/sensor.capnp"))
        .file(format!("{standard}/pointcloud.capnp"))
        .file(format!("{standard}/packedelementfield.capnp"))
        .file(format!("{standard}/pose.capnp"))
        .file(format!("{standard}/quaternion.capnp"))
        .file(format!("{standard}/timestamp.capnp"))
        .file(format!("{standard}/vector3.capnp"))
        .run()?;
    Ok(())
}
