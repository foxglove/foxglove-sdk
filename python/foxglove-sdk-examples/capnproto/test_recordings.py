import base64
import json
import struct
import subprocess
from pathlib import Path
from threading import Event

import capnp
import foxglove
import pytest
from foxglove.websocket import ChannelView, Client, ServerListener
from mcap.reader import make_reader
from record import HERE, SCHEMAS, load_standard, messages, record
from websockets.sync.client import connect


def decode(source, root, data):
    result = subprocess.run(
        ["capnp", "convert", "binary:json", source, root],
        input=data,
        capture_output=True,
        check=True,
    )
    return json.loads(result.stdout)


def check_recording(path):
    with path.open("rb") as stream:
        recordings = {
            channel.topic: (schema, channel, msg)
            for schema, channel, msg in make_reader(stream).iter_messages()
        }
    assert recordings.keys() == {"/sensor", "/cloud"}
    compiler_schema = Path(capnp.__file__).with_name("schema.capnp")
    request_type = capnp.load(
        str(compiler_schema), imports=[str(compiler_schema.resolve().parent.parent)]
    ).CodeGeneratorRequest

    for topic, schema_directory, name, typename, imported in (
        (
            "/sensor",
            HERE,
            "telemetry.capnp",
            "Telemetry.Reading",
            "sensor.capnp:Sensor",
        ),
        (
            "/cloud",
            SCHEMAS,
            "foxglove/pointcloud.capnp",
            "PointCloud",
            "foxglove/timestamp.capnp:Timestamp",
        ),
    ):
        schema, channel, message = recordings[topic]
        assert schema.encoding == channel.message_encoding == "capnproto"
        assert schema.name == f"{name}:{typename}"
        with request_type.from_bytes(schema.data) as request:
            assert (
                sum(
                    node.displayName == schema.name
                    and node.which() == "struct"
                    and not node.struct.isGroup
                    for node in request.nodes
                )
                == 1
            )
            assert imported in {node.displayName for node in request.nodes}
        value = decode(schema_directory / name, typename, message.data)

        if topic == "/sensor":
            assert struct.unpack_from("<I", message.data)[0] > 0
            assert value == {"sensor": {"name": "lidar"}, "samples": [1, -2, 3]}
        else:
            assert value["timestamp"] == {"sec": 123, "nsec": 456}
            assert value["frameId"] == "lidar"
            assert value["pointStride"] == 8
            assert value["pose"]["orientation"]["w"] == 1
            assert value["fields"] == [
                {"name": "x", "offset": 0, "type": "float32"},
                {"name": "y", "offset": 4, "type": "float32"},
            ]
            assert bytes(value["data"]) == struct.pack("<ff", 1.0, 2.0)


def test_mcap(tmp_path):
    path = tmp_path / "test.mcap"
    record(path)
    check_recording(path)


def test_optional_scalar_distinguishes_absent_from_zero():
    joint_state = load_standard("JointState").JointState
    message = joint_state.new_message()
    message.init("position").value = 0
    value = decode(
        SCHEMAS / "foxglove" / "jointstate.capnp", "JointState", message.to_bytes()
    )
    assert value["position"] == {"value": 0}
    assert "velocity" not in value


@pytest.mark.parametrize("version", ["foxglove.sdk.v1", "foxglove.sdk.v1.1"])
def test_websocket(version):
    context = foxglove.Context()
    channels = messages(context)
    subscribed = {channel.id(): Event() for channel, _ in channels}

    class Listener(ServerListener):
        def on_subscribe(self, client: Client, channel: ChannelView) -> None:
            subscribed[channel.id].set()

    with pytest.raises(TypeError, match="Invalid schema type"):
        foxglove.Channel("/missing", message_encoding="capnproto", context=context)
    foxglove.Channel(
        "/mismatch",
        message_encoding="capnproto",
        schema=foxglove.Schema(name="invalid", encoding="jsonschema", data=b"{}"),
        context=context,
    )

    server = foxglove.start_server(port=0, context=context, server_listener=Listener())
    try:
        with connect(f"ws://127.0.0.1:{server.port}", subprotocols=[version]) as client:
            assert client.subprotocol == version
            assert json.loads(client.recv(timeout=5))["op"] == "serverInfo"
            advertise = json.loads(client.recv(timeout=5))
            assert advertise["op"] == "advertise"
            advertised = {channel["id"]: channel for channel in advertise["channels"]}
            assert advertised.keys() == subscribed.keys()
            table = {schema["id"]: schema for schema in advertise.get("schemas", [])}

            for subscription_id, (channel, payload) in enumerate(channels, start=1):
                registration = advertised[channel.id()]
                schema = channel.schema()
                assert registration["encoding"] == "capnproto"
                if version == "foxglove.sdk.v1.1":
                    entry = table[registration["schemaId"]]
                    assert entry["name"] == schema.name
                    assert entry["encoding"] == "capnproto"
                    assert base64.b64decode(entry["data"], validate=True) == schema.data
                else:
                    assert registration["schemaName"] == schema.name
                    assert registration["schemaEncoding"] == "capnproto"
                    assert (
                        base64.b64decode(registration["schema"], validate=True)
                        == schema.data
                    )
                client.send(
                    json.dumps(
                        {
                            "op": "subscribe",
                            "subscriptions": [
                                {"id": subscription_id, "channelId": channel.id()}
                            ],
                        }
                    )
                )
                assert subscribed[channel.id()].wait(5)
                channel.log(payload, log_time=123)
                frame = client.recv(timeout=5)
                header = struct.pack("<BIQ", 1, subscription_id, 123)
                assert frame == header + payload
    finally:
        server.stop()


if __name__ == "__main__":
    import sys

    for recording in sys.argv[1:]:
        check_recording(Path(recording))
