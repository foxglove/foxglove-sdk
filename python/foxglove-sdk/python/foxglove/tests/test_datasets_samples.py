import pickle
from collections.abc import Generator
from datetime import datetime, timedelta
from types import SimpleNamespace

import pytest
from foxglove.datasets import EpisodeReader
from foxglove.datasets.reader import _Episode
from foxglove.datasets.samples import CameraFrames, Latest, Next, SampleSpec
from mcap.decoder import DecoderFactory
from mcap.records import Channel, Message

from .datasets_helpers import START, START_NS, Client

pytest.importorskip("av")
np = pytest.importorskip("numpy")

from .test_datasets_video import MessageTuple, messages  # noqa: E402

_SECOND_NS = 1_000_000_000


class SampleClient(Client):
    def __init__(self, fields: list[MessageTuple]) -> None:
        super().__init__()
        self.rows = sorted(messages() + fields, key=lambda row: row[2].log_time)

    def iter_messages(
        self,
        *,
        episode_id: str,
        episode_version: int,
        topics: list[str],
        decoder_factories: list[DecoderFactory] | None = None,
        start: datetime | None = None,
        end: datetime | None = None,
    ) -> Generator[MessageTuple, None, None]:
        self.calls.append((episode_id, topics))
        first = start if start is not None else START + timedelta(seconds=1)
        last = end if end is not None else START + timedelta(seconds=4)
        first_ns = START_NS + ((first - START) // timedelta(microseconds=1)) * 1000
        last_ns = START_NS + ((last - START) // timedelta(microseconds=1)) * 1000
        try:
            for row in self.rows:
                if row[1].topic in topics and first_ns <= row[2].log_time <= last_ns:
                    yield row
        finally:
            self.closed.append(episode_id)


def _row(topic: str, seconds: int, payload: object, *, nanos: int = 0) -> MessageTuple:
    channel = Channel(
        id=2 if topic == "/obs" else 3,
        topic=topic,
        schema_id=0,
        message_encoding="json",
        metadata={},
    )
    message = Message(
        channel_id=channel.id,
        log_time=START_NS + seconds * _SECOND_NS + nanos,
        publish_time=0,
        sequence=0,
        data=b"",
    )
    return None, channel, message, payload


def _reader(client: SampleClient, spec: SampleSpec) -> EpisodeReader:
    episode = _Episode(
        "episode",
        START + timedelta(seconds=1),
        START + timedelta(seconds=4),
        version=1,
    )
    return EpisodeReader(episode, spec.topics, client)


def test_sample_aligns_log_time_at_boundaries() -> None:
    spec = SampleSpec(
        CameraFrames("/camera", output="image"),
        {
            "state": Latest("/obs", "joints.position", timedelta(seconds=1)),
            "actions": Next("/action", "value", count=2, dtype="float64"),
        },
    )
    spec = pickle.loads(pickle.dumps(spec))
    client = SampleClient(
        [
            _row("/obs", 1, {"joints": {"position": [0, 1]}}),
            _row("/obs", 1, SimpleNamespace(joints=SimpleNamespace(position=[2, 3]))),
            _row("/obs", 3, {"joints": {"position": [4, 5]}}, nanos=1),
            *[_row("/action", time, {"value": [time, -time]}) for time in range(1, 7)],
            _row("/action", 4, {"value": [40, -40]}),
        ]
    )
    reader = _reader(client, spec)
    first, second = list(spec(reader))
    assert spec.topics == ("/camera", "/obs", "/action")
    assert client.calls == [("episode", ["/obs", "/action"]), ("episode", ["/camera"])]
    assert client.closed == ["episode", "episode"]
    assert first["image"].shape == (32, 48, 3)
    assert first["image"].dtype == np.uint8
    assert first["state"].dtype == np.float32
    assert first["actions"].dtype == np.float64
    np.testing.assert_array_equal(first["state"], [2, 3])
    np.testing.assert_array_equal(first["actions"], [[2, -2], [3, -3]])
    np.testing.assert_array_equal(second["actions"], [[3, -3], [4, -4]])
    first["state"][0] = 99
    np.testing.assert_array_equal(second["state"], [2, 3])


def test_missing_field_drops_its_window_and_missing_topic_drops_episode() -> None:
    client = SampleClient(
        [
            _row("/action", 2, {}),
            _row("/action", 3, {"value": 3}),
        ]
    )
    spec = SampleSpec(CameraFrames("/camera"), {"action": Next("/action", "value", 1)})
    (sample,) = list(spec(_reader(client, spec)))
    np.testing.assert_array_equal(sample["action"], [3])

    spec = SampleSpec(
        CameraFrames("/camera"),
        {"missing": Latest("/obs", "value", timedelta(seconds=5))},
    )
    assert list(spec(_reader(client, spec))) == []


def test_closing_sample_iterator_closes_camera_stream() -> None:
    spec = SampleSpec(CameraFrames("/camera"), {})
    client = SampleClient([])
    reader = _reader(client, spec)
    samples = spec(reader)
    assert set(next(samples)) == {"image"}
    samples.close()
    assert client.closed == ["episode"]
    assert not reader._streams
