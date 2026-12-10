from collections.abc import Generator
from datetime import datetime, timedelta
from typing import Any

import pytest
from mcap.decoder import DecoderFactory
from mcap.records import Channel, Message

pytest.importorskip("av")
pytest.importorskip("torch")

from foxglove.datasets.samples import CameraFrames, Latest, Next  # noqa: E402
from foxglove.datasets.torch import TorchSampleDataset, read_samples  # noqa: E402
from torch.utils.data import DataLoader  # noqa: E402

from .test_datasets_video import START_NS, MessageTuple, VideoClient  # noqa: E402


class SampleClient(VideoClient):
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
        if topics == ["/camera"]:
            yield from super().iter_messages(
                episode_id=episode_id,
                episode_version=episode_version,
                topics=topics,
                decoder_factories=decoder_factories,
                start=start,
                end=end,
            )
            return

        assert topics == ["/measurements"]
        self.calls.append((episode_id, topics))
        count = {"a": 4, "b": 0, "c": 3, "d": 4}[episode_id]
        base = (ord(episode_id) - ord("a")) * 10
        channel = Channel(
            id=2, topic=topics[0], schema_id=0, message_encoding="json", metadata={}
        )
        for index in range(count + 1):
            stamp = START_NS + index * 1_000_000_000
            yield (
                None,
                channel,
                Message(channel.id, stamp, b"", stamp, index),
                {"id": base + index},
            )


def _read_samples(**kwargs: Any) -> TorchSampleDataset:
    return read_samples(
        "dataset",
        version=7,
        anchor=CameraFrames("/camera"),
        fields={
            "id": Latest("/measurements", "id", timedelta(0), dtype="int64"),
            "next_id": Next("/measurements", "id", 1, dtype="int64"),
        },
        **kwargs,
    )


def test_sample_indices_count_only_complete_anchors_and_group_batch_reads() -> None:
    client = SampleClient()
    dataset = _read_samples(client_factory=lambda: client, shuffle=False)
    assert len(dataset) == 11
    assert client.calls == [
        (episode, [topic])
        for episode in ("a", "b", "c", "d")
        for topic in ("/measurements", "/camera")
    ]

    client.calls.clear()
    rows = dataset.__getitems__([6, 2, 4, 1, 6])
    assert [row["id"].item() for row in rows] == [22, 2, 20, 1, 22]
    assert [row["next_id"].tolist() for row in rows] == [[23], [3], [21], [2], [23]]
    assert all(row["image"].shape == (32, 48, 3) for row in rows)
    assert client.calls == [
        ("c", ["/measurements"]),
        ("c", ["/camera"]),
        ("a", ["/measurements"]),
        ("a", ["/camera"]),
    ]
    with pytest.raises(IndexError, match="sample index out of range"):
        dataset[len(dataset)]


def test_shuffled_sample_order_across_epochs_ranks_and_persistent_workers() -> None:
    full = _read_samples(client_factory=SampleClient, seed=17)
    ranks = [
        _read_samples(client_factory=SampleClient, seed=17, rank=rank, world_size=2)
        for rank in range(2)
    ]
    loaders = [
        DataLoader(ranks[0], batch_size=4),
        DataLoader(
            ranks[1],
            batch_size=3,
            num_workers=2,
            multiprocessing_context="spawn",
            persistent_workers=True,
        ),
    ]
    orders = []
    for epoch in (0, 1, 0):
        full.set_epoch(epoch)
        expected = [
            row["id"].item() for row in full.__getitems__(list(range(len(full))))
        ]
        assert sorted(expected) == [0, 1, 2, 3, 20, 21, 22, 30, 31, 32, 33]
        assert expected != sorted(expected)
        for rank, (dataset, loader) in enumerate(zip(ranks, loaders, strict=True)):
            dataset.set_epoch(epoch)
            assert [value for batch in loader for value in batch["id"].tolist()] == (
                expected[rank::2]
            )
        orders.append(expected)
    assert orders[0] == orders[2]
    assert orders[0] != orders[1]
