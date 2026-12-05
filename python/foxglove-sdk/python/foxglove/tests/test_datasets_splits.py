"""Recording-safe dataset split membership and adapter planning."""

import copy
import json
import pickle
from collections.abc import Iterator
from dataclasses import asdict
from typing import Any

import pytest
from foxglove.datasets import DatasetSplit, EpisodeReader, SplitSummary, inspect_splits
from foxglove.datasets.reader import _Plan, _plan
from foxglove.datasets.splits import SplitName

from .datasets_helpers import Client, Page


class SplitPage(Page):
    def __init__(self, entries: list[dict[str, Any]]) -> None:
        self.entries = entries

    def auto_paging_iter(self) -> Iterator[dict[str, Any]]:
        yield from self.entries


class SplitClient(Client):
    def __init__(self, entries: Any = None) -> None:
        super().__init__()
        self.entries = list(Page().auto_paging_iter()) if entries is None else entries
        for entry in self.entries:
            entry["episode"].setdefault("recordings", [{"id": entry["episode"]["id"]}])
        self.includes: list[bool] = []
        self.properties_queries: list[str | None] = []

    def get_dataset_version_episodes(self, **kwargs: Any) -> Any:
        self.includes.append(kwargs["include_recordings"])
        query = kwargs.get("properties_query")
        self.properties_queries.append(query)
        entries = self.entries
        if query == "label:left":
            entries = [e for e in self.entries if e["episode"]["id"] == "a"]
        elif query == "label:endpoints":
            entries = [e for e in self.entries if e["episode"]["id"] in ("a", "c")]
        elif query == "label:missing":
            entries = []
        return SplitPage(entries)


def plan(client: Any, split: Any = None, name: Any = None, **kwargs: Any) -> _Plan:
    return _plan(
        "dataset",
        7,
        ["/topic"],
        lambda: client,
        split_config=split,
        split=name,
        **kwargs,
    )


def pools(client: Any, split: Any) -> Any:
    return {
        name: {episode.id for episode in plan(client, split, name).episodes}
        for name in ("train", "validation", "test")
    }


def test_membership_covers_version_and_ignores_pagination_order() -> None:
    client = SplitClient()
    split = DatasetSplit(seed=17)
    first = pools(client, split)
    client.entries.reverse()
    assert pools(client, split) == first
    assert set.union(*first.values()) == {"a", "b", "c", "d"}
    assert sum(map(len, first.values())) == 4
    assert all(client.includes)
    assert all(ep.version == 2 for ep in plan(client, split, "train").episodes)


def test_recording_components_and_custom_groups_add_constraints() -> None:
    client = SplitClient()
    ids = {"a": ["r1"], "b": ["r1", "r2"], "c": ["r2"], "d": ["r3"]}
    for entry in client.entries:
        entry["episode"]["recordings"] = [
            {"id": rid} for rid in ids[entry["episode"]["id"]]
        ]
    for seed in range(20):
        result = pools(client, DatasetSplit(seed=seed))
        assert any({"a", "b", "c"} <= membership for membership in result.values())
        combined = pools(
            client,
            DatasetSplit(seed=seed, groups={"a": "x", "b": "y", "c": "z", "d": "z"}),
        )
        assert any(
            membership == {"a", "b", "c", "d"} for membership in combined.values()
        )


@pytest.mark.parametrize("custom_groups", [False, True])
def test_fixed_split_assignments(custom_groups: bool) -> None:
    recordings: dict[str, tuple[str, ...]] = {
        f"ep_{i:02}": (f"rec_{i:02}",) for i in range(12)
    }
    recordings["ep_link"] = ("rec_02", "rec_01")
    groups = {episode_id: episode_id for episode_id in recordings}
    groups["ep_08"] = groups["ep_06"]
    config = DatasetSplit(
        train=0.5,
        validation=0.25,
        test=0.25,
        seed=17,
        groups=groups if custom_groups else None,
    )
    expected = {
        "train": {"ep_04", "ep_06", "ep_07", "ep_09", "ep_10"},
        "validation": {"ep_01", "ep_02", "ep_03", "ep_05", "ep_link"},
        "test": {"ep_00", "ep_08", "ep_11"},
    }
    if custom_groups:
        expected = {
            "train": {"ep_00", "ep_04", "ep_05", "ep_06", "ep_07", "ep_08", "ep_10"},
            "validation": {"ep_01", "ep_02", "ep_03", "ep_09", "ep_link"},
            "test": {"ep_11"},
        }
    for metadata in (recordings, dict(reversed(list(recordings.items())))):
        actual = {
            name: {
                episode_id for episodes in partition.values() for episode_id in episodes
            }
            for name, partition in config._partition(metadata).items()
        }
        assert actual == expected


@pytest.mark.parametrize("custom_groups", [False, True])
def test_adding_episodes_on_existing_recordings_preserves_membership(
    custom_groups: bool,
) -> None:
    before = {f"ep_b{i}": (f"rec_{i}",) for i in range(100)}
    after = {**before, **{f"ep_a{i}": (f"rec_{i}",) for i in range(100)}}
    assignments = []
    for recordings in (before, after):
        config = DatasetSplit(
            train=0.5,
            validation=0.25,
            test=0.25,
            seed=17,
            groups=(
                {ep: ids[0] for ep, ids in recordings.items()}
                if custom_groups
                else None
            ),
        )
        assignments.append(
            {
                episode_id: name
                for name, partition in config._partition(recordings).items()
                for episodes in partition.values()
                for episode_id in episodes
            }
        )
    for i in range(100):
        assert assignments[0][f"ep_b{i}"] == assignments[1][f"ep_b{i}"]
        assert assignments[0][f"ep_b{i}"] == assignments[1][f"ep_a{i}"]


def test_adding_recordings_to_custom_groups_preserves_membership() -> None:
    before = {"ep_b": ("rec_5",), "ep_c": ("rec_6",)}
    after = {**before, "ep_a": ("rec_0",)}
    for seed in range(20):
        config = DatasetSplit(
            train=0.5,
            validation=0.25,
            test=0.25,
            seed=seed,
            groups=dict.fromkeys(before, "site"),
        )
        extended = DatasetSplit(
            train=0.5,
            validation=0.25,
            test=0.25,
            seed=seed,
            groups=dict.fromkeys(after, "site"),
        )
        for name in ("train", "validation", "test"):
            original = config._select(before, name)
            assert extended._select(after, name) == (set(after) if original else set())


def test_sequence_groups_are_snapshotted() -> None:
    groups = [["a", "site"], ["b", "site"], ["c", "other"], ["d", "other"]]
    config = DatasetSplit(groups=groups)
    expected = pools(SplitClient(), config)
    groups[0][1] = "other"
    groups.append(["extra", "site"])
    assert pools(SplitClient(), config) == expected


@pytest.mark.parametrize(
    "groups", [None, {}, {"a": "site", "b": "site", "c": "other", "d": "other"}]
)
def test_split_configuration_serialization(groups: Any) -> None:
    config = DatasetSplit(seed=17, groups=groups)
    restored = (
        pickle.loads(pickle.dumps(config)),
        copy.deepcopy(config),
        DatasetSplit(**asdict(config)),
        DatasetSplit(**json.loads(json.dumps(asdict(config)))),
    )
    for snapshot in restored:
        assert snapshot == config
        assert hash(snapshot) == hash(config)
        if groups != {}:
            assert pools(SplitClient(), snapshot) == pools(SplitClient(), config)
    if groups:
        reordered = DatasetSplit(seed=17, groups=dict(reversed(list(groups.items()))))
        assert config == reordered
        assert hash(config) == hash(reordered)


def test_seed_changes_membership_without_using_global_randomness() -> None:
    recordings = {str(index): (str(index),) for index in range(100)}
    assert DatasetSplit(seed=1)._select(recordings, "train") != DatasetSplit(
        seed=2
    )._select(recordings, "train")


def test_disabled_split_preserves_request_and_empty_pools_are_valid() -> None:
    client = SplitClient()
    assert len(plan(client).episodes) == 4
    assert client.includes == [False]
    result = pools(client, DatasetSplit(train=1, validation=0, test=0))
    assert result == {"train": {"a", "b", "c", "d"}, "validation": set(), "test": set()}
    assert pools(SplitClient([]), DatasetSplit()) == {
        "train": set(),
        "validation": set(),
        "test": set(),
    }


@pytest.mark.parametrize(
    "kwargs",
    [
        dict(train=-1),
        dict(train=float("nan")),
        dict(test=float("inf")),
        dict(train=0),
        dict(seed=True),
        dict(seed=1.5),
        dict(groups={"a": ""}),
        dict(groups=(("a", "x"), ("a", "y"))),
        dict(groups=(("a",),)),
        dict(groups="invalid"),
        dict(groups=["ax"]),
        dict(groups=[b"ax"]),
        dict(groups=[["a", "x"], ["a", "y"]]),
        dict(groups=[["a"]]),
        dict(groups=[["a", "x", "extra"]]),
        dict(groups=[["a", ""]]),
        dict(groups=[["a", 1]]),
        dict(groups=b"ax"),
    ],
)
def test_invalid_configuration(kwargs: Any) -> None:
    with pytest.raises(ValueError):
        DatasetSplit(**kwargs)


@pytest.mark.parametrize(
    "recordings", [None, [], [{"id": ""}], [{"id": 4}], [{}], ["rec"]]
)
def test_missing_recording_ids_fail_closed(recordings: Any) -> None:
    client = SplitClient()
    client.entries[0]["episode"]["recordings"] = recordings
    with pytest.raises(ValueError, match="recording IDs"):
        plan(client, DatasetSplit(), "train")


def test_group_mapping_is_snapshotted_and_requires_complete_version() -> None:
    mapping = {key: key for key in "abcd"}
    split = DatasetSplit(groups=mapping)
    before = pools(SplitClient(), split)
    mapping["a"] = "b"
    assert pools(SplitClient(), split) == before
    with pytest.raises(ValueError, match="cover exactly"):
        plan(SplitClient(), DatasetSplit(groups={"a": "x"}), "train")


@pytest.mark.parametrize(
    "split,name", [(None, "train"), (DatasetSplit(), None), (DatasetSplit(), "eval")]
)
def test_split_name_validation(split: Any, name: Any) -> None:
    with pytest.raises(ValueError):
        plan(SplitClient(), split, name)


def test_inspection_counts_connected_groups_without_reading_messages() -> None:
    client = SplitClient()
    recording_ids = {"a": ["r1"], "b": ["r1", "r2"], "c": ["r2"], "d": ["r3"]}
    for entry in client.entries:
        entry["episode"]["recordings"] = [
            {"id": recording_id}
            for recording_id in recording_ids[entry["episode"]["id"]]
        ]
    for seed in range(10):
        config = DatasetSplit(seed=seed)
        summary = inspect_splits(
            "dataset", version=7, split_config=config, client_factory=lambda: client
        )
        assert sum(counts.group_count for counts in summary.values()) == 2
        assert sum(counts.episode_count for counts in summary.values()) == 4
        for name, membership in pools(client, config).items():
            assert summary[name].episode_count == len(membership)
            expected_groups = int("a" in membership) + int("d" in membership)
            assert summary[name].group_count == expected_groups
    assert client.calls == []
    assert all(client.includes)
    config = DatasetSplit(
        train=1, validation=0, test=0, groups=dict.fromkeys("abcd", "site")
    )
    assert inspect_splits(
        "dataset", version=7, split_config=config, client_factory=lambda: client
    ) == {
        "train": SplitSummary(group_count=1, episode_count=4),
        "validation": SplitSummary(group_count=0, episode_count=0),
        "test": SplitSummary(group_count=0, episode_count=0),
    }


def test_inspection_preserves_empty_splits() -> None:
    summary = inspect_splits(
        "dataset",
        version=7,
        split_config=DatasetSplit(),
        client_factory=lambda: SplitClient([]),
    )
    assert summary == {
        "train": SplitSummary(group_count=0, episode_count=0),
        "validation": SplitSummary(group_count=0, episode_count=0),
        "test": SplitSummary(group_count=0, episode_count=0),
    }


def test_inspection_reads_uncommitted_draft() -> None:
    committed = inspect_splits(
        "dataset", version=7, split_config=DatasetSplit(), client_factory=SplitClient
    )
    client = SplitClient()
    client.get_dataset_version = lambda **kwargs: {  # type: ignore[method-assign]
        "committed_at": None,
        "has_missing_recordings": False,
    }
    draft = inspect_splits(
        "dataset", version=7, split_config=DatasetSplit(), client_factory=lambda: client
    )
    assert draft == committed


@pytest.mark.parametrize("invalid", ["missing", "recording_ids", "groups"])
def test_inspection_rejects_invalid_metadata(invalid: str) -> None:
    client = SplitClient()
    config = DatasetSplit()
    if invalid == "missing":
        client.get_dataset_version = lambda **kwargs: {  # type: ignore[method-assign]
            "committed_at": "2026-01-01",
            "has_missing_recordings": True,
        }
    elif invalid == "recording_ids":
        client.entries[0]["episode"]["recordings"] = []
    else:
        config = DatasetSplit(groups={"a": "site"})
    with pytest.raises(ValueError):
        inspect_splits(
            "dataset", version=7, split_config=config, client_factory=lambda: client
        )


def test_object_storage_uses_same_membership_without_requiring_locations_for_foxglove() -> (
    None
):
    client = SplitClient()
    expected = pools(client, DatasetSplit(seed=2))
    for entry in client.entries:
        for recording in entry["episode"]["recordings"]:
            recording.update(
                available=True,
                location={
                    "scheme": "s3",
                    "bucket": "bucket",
                    "path": f"{recording['id']}.mcap",
                },
            )
    for name, ids in expected.items():
        result = plan(
            client,
            DatasetSplit(seed=2),
            name,
            source="object_storage",
            object_store_factory=lambda: None,
        )
        assert {episode.id for episode in result.episodes} == ids


def test_adapters_select_same_pool_and_read_pinned_episode_versions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pytest.importorskip("torch")
    ray = pytest.importorskip("ray")
    from foxglove.datasets.ray import read_dataset as read_ray
    from foxglove.datasets.torch import read_dataset as read_torch

    def first(episode: EpisodeReader) -> Iterator[dict[str, Any]]:
        yield {"id": next(episode.iter_messages())[3]}

    def consume(source: Any, **kwargs: Any) -> Any:
        return list(source._plan.read(source._plan.episodes, source._read_episode))

    monkeypatch.setattr(ray.data, "read_datasource", consume)
    for name in ("train", "validation", "test"):
        client = SplitClient()
        split = DatasetSplit(train=0.5, validation=0.25, test=0.25, seed=8)
        arguments: dict[str, Any] = dict(
            version=7,
            topics=["/topic"],
            read_episode=first,
            client_factory=lambda: client,
            split_config=split,
            split=name,
        )
        expected = {ep.id for ep in plan(client, split, name).episodes}
        ray_rows = read_ray("dataset", **arguments)
        assert {row["id"] for row in ray_rows} == expected
        torch_rows: list[dict[str, Any]] = []
        for rank in range(3):
            dataset = read_torch("dataset", rank=rank, world_size=3, **arguments)
            torch_rows.extend(dataset)
        assert {row["id"] for row in torch_rows} == expected
        assert len(torch_rows) == len(expected)


def test_properties_query_filters_splits_and_inspect_splits() -> None:
    client = SplitClient()
    split = DatasetSplit(train=0.5, validation=0.25, test=0.25, seed=8)
    summaries = inspect_splits(
        "dataset",
        version=7,
        split_config=split,
        properties_query="label:left",
        client_factory=lambda: client,
    )
    assert client.properties_queries == [None, "label:left"]
    assert sum(summary.episode_count for summary in summaries.values()) == 1
    assert sum(summary.group_count for summary in summaries.values()) == 1

    matched: set[str] = set()
    for name in ("train", "validation", "test"):
        result = plan(client, split, name, properties_query="label:left")
        assert len(result.episodes) == summaries[name].episode_count
        matched.update(ep.id for ep in result.episodes)
    assert matched == {"a"}

    empty_summaries = inspect_splits(
        "dataset",
        version=7,
        split_config=split,
        properties_query="label:missing",
        client_factory=lambda: client,
    )
    assert empty_summaries == {
        "train": SplitSummary(group_count=0, episode_count=0),
        "validation": SplitSummary(group_count=0, episode_count=0),
        "test": SplitSummary(group_count=0, episode_count=0),
    }

    with pytest.raises(TypeError, match="properties_query must be a string"):
        inspect_splits(
            "dataset",
            version=7,
            split_config=split,
            properties_query=123,  # type: ignore[arg-type]
            client_factory=lambda: client,
        )
    with pytest.raises(ValueError, match="properties_query must be nonempty"):
        inspect_splits(
            "dataset",
            version=7,
            split_config=split,
            properties_query="  ",
            client_factory=lambda: client,
        )


def test_properties_query_preserves_full_version_split_membership_and_custom_groups() -> (
    None
):
    client = SplitClient()
    # Episode "b" bridges recordings r1 and r2; "label:endpoints" excludes "b".
    ids = {"a": ["r1"], "b": ["r1", "r2"], "c": ["r2"], "d": ["r3"]}
    for entry in client.entries:
        entry["episode"]["recordings"] = [
            {"id": rid} for rid in ids[entry["episode"]["id"]]
        ]

    split_names: tuple[SplitName, ...] = ("train", "validation", "test")

    # Without custom groups, "a" and "c" must remain in the same split as in the
    # unfiltered version even though their bridging episode "b" is filtered out.
    for seed in range(20):
        split = DatasetSplit(train=0.5, validation=0.25, test=0.25, seed=seed)
        full_pools = pools(client, split)
        filtered_pools = {
            name: {
                ep.id
                for ep in plan(
                    client, split, name, properties_query="label:endpoints"
                ).episodes
            }
            for name in split_names
        }
        for name in split_names:
            assert filtered_pools[name] == full_pools[name] & {"a", "c"}
        summaries = inspect_splits(
            "dataset",
            version=7,
            split_config=split,
            properties_query="label:endpoints",
            client_factory=lambda: client,
        )
        for name in split_names:
            assert summaries[name].episode_count == len(filtered_pools[name])
            expected_groups = 1 if filtered_pools[name] else 0
            assert summaries[name].group_count == expected_groups

    # Custom groups covering the full dataset version work with properties_query.
    grouped_split = DatasetSplit(
        train=0.5,
        validation=0.25,
        test=0.25,
        seed=8,
        groups={"a": "session-1", "b": "session-1", "c": "session-2", "d": "session-2"},
    )
    full_grouped = pools(client, grouped_split)
    filtered_grouped = {
        name: {
            ep.id
            for ep in plan(
                client, grouped_split, name, properties_query="label:left"
            ).episodes
        }
        for name in split_names
    }
    for name in split_names:
        assert filtered_grouped[name] == full_grouped[name] & {"a"}
    grouped_summaries = inspect_splits(
        "dataset",
        version=7,
        split_config=grouped_split,
        properties_query="label:left",
        client_factory=lambda: client,
    )
    for name in split_names:
        assert grouped_summaries[name].episode_count == len(filtered_grouped[name])
