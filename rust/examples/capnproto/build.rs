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
        .file(format!("{standard}/PointCloud.capnp"))
        .file(format!("{standard}/PackedElementField.capnp"))
        .file(format!("{standard}/Pose.capnp"))
        .file(format!("{standard}/Quaternion.capnp"))
        .file(format!("{standard}/Timestamp.capnp"))
        .file(format!("{standard}/Vector3.capnp"))
        .run()?;
    Ok(())
}
