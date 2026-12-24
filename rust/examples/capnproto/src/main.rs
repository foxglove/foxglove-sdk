#![allow(
    non_snake_case,
    reason = "capnpc uses the schema filename for generated module references"
)]

use std::error::Error;
use std::fs;

use capnp::{message, serialize};
use foxglove::{ChannelBuilder, McapWriter, Schema};

capnp::generated_code!(pub mod telemetry_capnp);
capnp::generated_code!(pub mod sensor_capnp);
capnp::generated_code!(pub mod PointCloud_capnp);
capnp::generated_code!(pub mod PackedElementField_capnp);
capnp::generated_code!(pub mod Pose_capnp);
capnp::generated_code!(pub mod Quaternion_capnp);
capnp::generated_code!(pub mod Timestamp_capnp);
capnp::generated_code!(pub mod Vector3_capnp);

fn log_message(
    topic: &str,
    root: &str,
    descriptor: &str,
    message: &message::Builder<message::HeapAllocator>,
) -> Result<(), Box<dyn Error>> {
    let channel = ChannelBuilder::new(topic)
        .message_encoding("capnproto")
        .schema(Schema::new(root, "capnproto", fs::read(descriptor)?))
        .build_raw()?;
    channel.log(&serialize::write_message_to_words(message));
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [output, telemetry_schema, cloud_schema] = args.as_slice() else {
        return Err(
            "Usage: foxglove-capnp-example OUTPUT.mcap telemetry.schema pointcloud.schema".into(),
        );
    };
    let writer = McapWriter::new().create_new_buffered_file(output)?;

    let mut custom = message::Builder::new(message::HeapAllocator::new().first_segment_words(1));
    let mut reading = custom.init_root::<telemetry_capnp::telemetry::reading::Builder>();
    reading.reborrow().init_sensor().set_name("lidar");
    let mut samples = reading.init_samples(3);
    samples.set(0, 1);
    samples.set(1, -2);
    samples.set(2, 3);
    log_message(
        "/sensor",
        "telemetry.capnp:Telemetry.Reading",
        telemetry_schema,
        &custom,
    )?;

    let mut standard = message::Builder::new_default();
    let mut cloud = standard.init_root::<PointCloud_capnp::point_cloud::Builder>();
    let mut timestamp = cloud.reborrow().init_timestamp();
    timestamp.set_sec(123);
    timestamp.set_nsec(456);
    cloud.set_frame_id("lidar");
    cloud.reborrow().init_pose().init_orientation().set_w(1.0);
    cloud.set_point_stride(8);
    let mut fields = cloud.reborrow().init_fields(2);
    for (index, (name, offset)) in [("x", 0), ("y", 4)].into_iter().enumerate() {
        let mut field = fields.reborrow().get(index as u32);
        field.set_name(name);
        field.set_offset(offset);
        field.set_type(PackedElementField_capnp::NumericType::Float32);
    }
    cloud.set_data(&[0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0x40]);
    log_message(
        "/cloud",
        "foxglove/PointCloud.capnp:PointCloud",
        cloud_schema,
        &standard,
    )?;
    writer.close()?;
    Ok(())
}
