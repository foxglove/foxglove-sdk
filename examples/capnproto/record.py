import argparse
import struct
import subprocess
from pathlib import Path

import capnp
import foxglove

HERE = Path(__file__).resolve().parent
SCHEMAS = HERE.parents[1] / "schemas" / "capnp"


def load_standard(name):
    # Resolve the standard C++ annotation import using pycapnp's bundled schemas.
    return capnp.load(
        str(SCHEMAS / "foxglove" / f"{name.lower()}.capnp"),
        imports=[str(Path(capnp.__file__).resolve().parent.parent)],
    )


def make_channel(topic, schema_root, schema_path, type_name, context):
    schema_data = subprocess.check_output(
        [
            "capnp",
            "compile",
            f"--src-prefix={schema_root}",
            "-o-",
            schema_root / schema_path,
        ],
    )
    return foxglove.Channel(
        topic,
        message_encoding="capnproto",
        schema=foxglove.Schema(
            name=f"{schema_path}:{type_name}", encoding="capnproto", data=schema_data
        ),
        context=context,
    )


def messages(context):
    reading = capnp.load(str(HERE / "telemetry.capnp")).Telemetry.Reading
    # A small first segment demonstrates that multipart frames can be logged as-is.
    sensor = reading.new_message(num_first_segment_words=1)
    sensor.init("sensor").name = "lidar"
    sensor.samples = [1, -2, 3]

    point_cloud = load_standard("PointCloud").PointCloud
    cloud = point_cloud.new_message()
    cloud.timestamp.sec = 123
    cloud.timestamp.nsec = 456
    cloud.frameId = "lidar"
    cloud.pose.orientation.w = 1.0
    cloud.pointStride = 8
    for index, field in enumerate(cloud.init("fields", 2)):
        field.name = ("x", "y")[index]
        field.offset = 4 * index
        field.type = "float32"
    cloud.data = struct.pack("<ff", 1.0, 2.0)

    return [
        (
            make_channel(
                "/sensor", HERE, "telemetry.capnp", "Telemetry.Reading", context
            ),
            sensor.to_bytes(),
        ),
        (
            make_channel(
                "/cloud", SCHEMAS, "foxglove/pointcloud.capnp", "PointCloud", context
            ),
            cloud.to_bytes(),
        ),
    ]


def record(path):
    context = foxglove.Context()
    with foxglove.open_mcap(path, context=context):
        for channel, payload in messages(context):
            channel.log(payload)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Record custom and standard Cap'n Proto messages"
    )
    parser.add_argument("path", type=Path)
    record(parser.parse_args().path)
