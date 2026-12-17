fn main() -> Result<(), Box<dyn std::error::Error>> {
    let custom = "..";
    let standard = "../../../schemas/capnp/foxglove";
    println!("cargo:rerun-if-changed={custom}/Telemetry.capnp");
    println!("cargo:rerun-if-changed={custom}/Sensor.capnp");
    println!("cargo:rerun-if-changed={standard}");

    capnpc::CompilerCommand::new()
        .src_prefix(custom)
        .src_prefix(standard)
        .file(format!("{custom}/Telemetry.capnp"))
        .file(format!("{custom}/Sensor.capnp"))
        .file(format!("{standard}/PointCloud.capnp"))
        .file(format!("{standard}/PackedElementField.capnp"))
        .file(format!("{standard}/Pose.capnp"))
        .file(format!("{standard}/Quaternion.capnp"))
        .file(format!("{standard}/Timestamp.capnp"))
        .file(format!("{standard}/Vector3.capnp"))
        .run()?;
    Ok(())
}
