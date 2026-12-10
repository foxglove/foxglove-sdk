"""Load dataset versions with PyTorch; requires ``foxglove-sdk[torch]``."""

from __future__ import annotations

from bisect import bisect_right
from collections import defaultdict
from collections.abc import Iterator, Mapping, Sequence
from contextlib import closing
from random import Random
from typing import TYPE_CHECKING, Any, Literal, TypeVar

import torch.distributed as distributed
from torch import Generator, Tensor, as_tensor, int64, randperm, tensor
from torch.utils.data import Dataset, IterableDataset, get_worker_info

from .reader import ClientFactory, EpisodeReader, ReadEpisode, _Plan, _plan
from .samples import CameraFrames, Latest, Next, SampleSpec
from .splits import DatasetSplit, SplitName
from .storage import ObjectStoreFactory

if TYPE_CHECKING:
    from .reader import _Episode

_T = TypeVar("_T")
_Sample = dict[str, Any]


def to_image_tensor(frame: Mapping[str, Any]) -> Tensor:
    """Convert channels-last images to a contiguous channels-first tensor.

    :param frame: Required. A sample or batch whose ``image`` is a NumPy array or
        Tensor shaped ``[..., H, W, 3]``.
    :returns: The image shaped ``[..., 3, H, W]``. Preserves dtype and device.
    :raises KeyError: If ``frame`` has no ``"image"`` entry.
    :raises ValueError: If ``image`` is not shaped ``[..., H, W, 3]``.

    Example::

        import torch
        from foxglove.datasets.torch import to_image_tensor

        batch = {"image": torch.zeros(8, 4, 8, 3)}
        images = to_image_tensor(batch)
    """
    image = as_tensor(frame["image"])
    if image.ndim < 3 or image.shape[-1] != 3:
        raise ValueError(
            f"Expected a channels-last RGB image [..., H, W, 3], got shape {tuple(image.shape)}"
        )
    return image.movedim(-1, -3).contiguous()


class TorchDataset(IterableDataset[_T]):
    """An episode iterable created by :func:`read_dataset`.

    Call :meth:`set_epoch` before each new DataLoader pass to select its episode
    order. Epoch updates are shared with spawned and persistent loader workers.
    """

    def __init__(
        self,
        plan: _Plan,
        read_episode: ReadEpisode[_T],
        rank: int,
        world_size: int,
        *,
        shuffle: bool = False,
        seed: int = 0,
    ) -> None:
        self._plan = plan
        self._read_episode = read_episode
        self._rank = rank
        self._world_size = world_size
        self._seed = seed
        self._epoch = (
            tensor(0, dtype=int64, device="cpu").share_memory_() if shuffle else None
        )

    def set_epoch(self, epoch: int) -> None:
        """Select the epoch for the next iteration (initially zero).

        Set it in every rank before starting the next DataLoader iteration, after
        completing the previous pass. Active iterators retain the order they
        started with. For a dataset created with ``shuffle=True``, the epoch
        selects the episode order.

        :param epoch: Required. A nonnegative signed 64-bit integer.
        :raises TypeError: If ``epoch`` is not an integer.
        :raises ValueError: If ``epoch`` is negative or greater than ``2**63 - 1``.

        Example::

            from torch.utils.data import DataLoader

            for epoch in range(3):
                ds.set_epoch(epoch)
                for batch in DataLoader(ds, batch_size=8):
                    ...
        """
        _validate_epoch(epoch)
        if self._epoch is not None:
            self._epoch.fill_(epoch)

    def __iter__(self) -> Iterator[_T]:
        episodes: Sequence[_Episode] = self._plan.episodes
        if self._epoch is not None:
            shuffled = list(episodes)
            Random(self._seed + int(self._epoch.item())).shuffle(shuffled)
            episodes = shuffled
        # Partition ranks first, so ranks can use different numbers of loader workers.
        episodes = episodes[self._rank :: self._world_size]
        worker = get_worker_info()
        if worker is not None:
            episodes = episodes[worker.id :: worker.num_workers]
        return self._plan.read(episodes, self._read_episode)


def _validate_epoch(epoch: int) -> None:
    if isinstance(epoch, bool) or not isinstance(epoch, int):
        raise TypeError("epoch must be an integer")
    if not 0 <= epoch < 2**63:
        raise ValueError("epoch must be between 0 and 2**63 - 1")


def _resolve_rank(rank: int | None, world_size: int | None) -> tuple[int, int]:
    if (rank is None) != (world_size is None):
        raise ValueError("rank and world_size must be provided together")
    if rank is None or world_size is None:
        active = distributed.is_available() and distributed.is_initialized()
        rank = distributed.get_rank() if active else 0
        world_size = distributed.get_world_size() if active else 1
    if not 0 <= rank < world_size:
        raise ValueError("Require world_size > 0 and 0 <= rank < world_size")
    return rank, world_size


class TorchSampleDataset(Dataset[_Sample]):
    """A rank's map-style view of the eligible samples created by :func:`read_samples`."""

    def __init__(
        self,
        plan: _Plan,
        spec: SampleSpec,
        rank: int,
        world_size: int,
        *,
        shuffle: bool,
        seed: int,
    ) -> None:
        self._plan = plan
        self._spec = spec
        self._rank = rank
        self._world_size = world_size
        self._seed = seed
        self._epoch = (
            tensor(0, dtype=int64, device="cpu").share_memory_() if shuffle else None
        )
        self._permutation: tuple[int, Tensor] | None = None
        self._offsets = [0]

        def count(episode: EpisodeReader) -> Iterator[int]:
            yield sum(1 for _ in spec(episode))

        for size in plan.read(plan.episodes, count):
            self._offsets.append(self._offsets[-1] + size)

    def __len__(self) -> int:
        return len(range(self._rank, self._offsets[-1], self._world_size))

    def __getstate__(self) -> dict[str, Any]:
        state = self.__dict__.copy()
        # Each process recreates this lazily for its current epoch.
        state["_permutation"] = None
        return state

    def set_epoch(self, epoch: int) -> None:
        """Select the shuffled sample order for the next DataLoader pass.

        Call this on every rank after the previous pass and before starting the
        next pass. Spawned and persistent workers see updates. The initial epoch
        is zero. Without shuffling, the order stays the same.
        """
        _validate_epoch(epoch)
        if self._epoch is not None:
            self._epoch.fill_(epoch)

    def _sample_order(self) -> Tensor | None:
        if self._epoch is None:
            return None
        epoch = int(self._epoch.item())
        cached = self._permutation
        if cached is None or cached[0] != epoch:
            generator = Generator(device="cpu").manual_seed(
                (self._seed + epoch) % 2**64
            )
            cached = (
                epoch,
                randperm(self._offsets[-1], generator=generator, device="cpu"),
            )
            self._permutation = cached
        return cached[1]

    def __getitem__(self, index: int) -> _Sample:
        return self.__getitems__([index])[0]

    def __getitems__(self, indices: list[int]) -> list[_Sample]:
        """Read each episode needed by a batch once and restore requested order."""
        size = len(self)
        if any(not 0 <= index < size for index in indices):
            raise IndexError("sample index out of range")
        if not indices:
            return []

        global_indices = [self._rank + index * self._world_size for index in indices]
        order = self._sample_order()
        if order is not None:
            global_indices = order[global_indices].tolist()

        requested: dict[str, dict[int, list[int]]] = {}
        episodes = []
        for position, global_index in enumerate(global_indices):
            episode_index = bisect_right(self._offsets, global_index) - 1
            episode = self._plan.episodes[episode_index]
            ordinal = global_index - self._offsets[episode_index]
            if episode.id not in requested:
                requested[episode.id] = defaultdict(list)
                episodes.append(episode)
            requested[episode.id][ordinal].append(position)

        def collect(episode: EpisodeReader) -> Iterator[tuple[int, _Sample]]:
            positions = requested[episode.id]
            with closing(self._spec(episode)) as samples:
                for ordinal, sample in enumerate(samples):
                    for position in positions.pop(ordinal, []):
                        yield position, sample
                    if not positions:
                        return
            raise RuntimeError("Sample count changed since indexing")

        rows = dict(self._plan.read(episodes, collect))
        return [rows[position] for position in range(len(indices))]


def read_dataset(
    dataset_id: str,
    *,
    version: int,
    topics: Sequence[str],
    read_episode: ReadEpisode[_T],
    source: Literal["foxglove", "object_storage"] = "foxglove",
    split_config: DatasetSplit | None = None,
    split: SplitName | None = None,
    include_properties: bool = False,
    properties_query: str | None = None,
    client_factory: ClientFactory | None = None,
    object_store_factory: ObjectStoreFactory | None = None,
    rank: int | None = None,
    world_size: int | None = None,
    shuffle: bool = False,
    seed: int | None = None,
) -> TorchDataset[_T]:
    """Return a :class:`TorchDataset` over a dataset version.

    Planning fetches only the episode list (ids, time windows, and, for object
    storage, recording locations). Messages are downloaded during iteration, and
    each new iteration rereads data. Factories and callbacks used by workers must
    be pickleable.

    :param dataset_id: Required. ID of the dataset.
    :param version: Required. Number of the dataset version to read: a committed
        version or the dataset's draft. The episode list is read once, during
        this call. A draft's episodes can change until the draft is committed,
        so separate calls, including the calls that different ranks make, can
        read different episode lists. Every call for a committed version reads
        the same list, so the shuffle order, split membership, and division of
        episodes among ranks are reproducible.
    :param topics: Required. Topics to stream. Must be nonempty.
    :param read_episode: Required. Callback that receives each
        :class:`~foxglove.datasets.EpisodeReader` and yields samples, such as
        tensors, tuples, or dictionaries. Use DataLoader's ``collate_fn`` for
        custom sample types.
    :param source: Optional. ``"foxglove"`` downloads messages through Foxglove.
        ``"object_storage"`` reads indexed MCAPs from S3, GCS, or Azure using
        recording locations and the worker's cloud credentials. No filesystem
        configuration is needed. Each MCAP file must have a summary. A file needs
        chunk indexes unless its summary reports zero messages, and every chunk
        that contains messages needs message indexes. Missing locations,
        unsupported schemes, and access failures raise errors. Use DataLoader's
        ``spawn`` multiprocessing context with cloud storage.
    :param split_config: Optional. Together with ``split``, selects a
        recording-safe train, validation, or test pool before worker partitioning.
        See :class:`foxglove.datasets.DatasetSplit`.
    :param split: Optional. The pool to read: ``"train"``, ``"validation"``, or
        ``"test"``. Requires ``split_config``.
    :param include_properties: Optional. ``True`` fetches each episode's
        properties from its pinned version for ``EpisodeReader.properties``. They
        are not fetched by default.
    :param properties_query: Optional. Server-side episode filter of
        space-separated ``key:value`` custom property terms. Evaluated during
        planning so only matching episodes are downloaded. Episodes that match
        every term are included. Works with or without ``include_properties``.
        When combined with ``split_config``, splits are computed over the full
        dataset version before intersecting with the matching episodes.
    :param client_factory: Optional. Callable that returns the API client, for
        custom authentication or endpoints. The default client reads
        ``FOXGLOVE_API_TOKEN`` from the environment. With
        ``source="object_storage"``, the factory runs only during planning and is
        not serialized. With ``source="foxglove"``, it also runs in each consuming
        process, so it must be pickleable.
    :param object_store_factory: Optional. Callable that returns an
        :class:`~foxglove.datasets.ObjectStore`, overriding built-in storage.
        Requires ``source="object_storage"``.
    :param rank: Optional. Distributed rank of this process. Supply together with
        ``world_size``. If both are omitted, they are captured here from
        ``torch.distributed``, before DataLoader workers start. If
        ``torch.distributed`` is not initialized, rank 0 and world size 1 are used.
    :param world_size: Optional. Number of distributed ranks. Episodes are divided
        among ranks, then among each rank's DataLoader workers, so each episode of
        a committed version is read once per pass. ``read_dataset`` already splits
        episodes by rank, so do not add a ``DistributedSampler``. Ranks can get
        different numbers of batches, because each rank reads whole episodes and
        episodes differ in length. Before the forward pass of each training step,
        call ``torch.distributed.all_reduce`` with ``ReduceOp.MIN`` on a tensor
        that is 1 if the rank has a batch and 0 if it does not, and stop the epoch
        on every rank when the result is 0. Every rank then takes the same number
        of optimizer steps.
    :param shuffle: Optional. ``True`` permutes episode metadata using
        ``seed + epoch`` before partitioning ranks and workers. The same seed,
        epoch, and episode list produce the same permutation; all ranks
        must use the same seed and epoch. Call :meth:`TorchDataset.set_epoch`
        between completed passes (initial epoch zero). Without shuffling, episodes
        retain sorted ID order. Samples within each episode keep callback order.
        Shuffling uses O(number of episodes) metadata references, without
        buffering message payloads. The dataset orders and partitions episodes
        itself, so leave DataLoader's ``shuffle`` and ``sampler`` options unset.
    :param seed: Optional. Shuffle seed. Must be a nonnegative integer and requires
        ``shuffle=True`` when supplied. If omitted or ``None``, shuffling uses seed
        zero.
    :returns: An iterable dataset of the samples that ``read_episode`` yields.
    :raises TypeError: If ``shuffle`` is not a bool, ``seed`` is not an integer,
        or ``properties_query`` is not a string.
    :raises ValueError: If an argument is invalid, ``FOXGLOVE_API_TOKEN`` is not
        set and no ``client_factory`` is given, the version contains missing
        recordings, ``split_config.groups`` does not cover exactly the version's
        episodes, an episode has no recording IDs when ``split_config`` is given,
        or, for object storage, a recording has no supported location.
    :raises RuntimeError: While iterating, if ``read_episode`` or a message stream
        raises. The message names the episode, dataset, and version, and the
        original exception is its ``__cause__``. DataLoader worker processes
        report the error to the main process as a new ``RuntimeError`` whose
        message contains the original traceback.

    Example::

        from foxglove.datasets.torch import read_dataset
        from foxglove.datasets.video import decode_h264

        ds = read_dataset("dset_123", version=2, topics=["/camera"],
                          read_episode=decode_h264)
    """
    if not isinstance(shuffle, bool):
        raise TypeError("shuffle must be a bool")
    if seed is not None:
        if isinstance(seed, bool) or not isinstance(seed, int):
            raise TypeError("seed must be an integer")
        if seed < 0:
            raise ValueError("seed must be nonnegative")
        if not shuffle:
            raise ValueError("seed requires shuffle=True")
    resolved_rank, resolved_world_size = _resolve_rank(rank, world_size)
    return TorchDataset(
        _plan(
            dataset_id,
            version,
            topics,
            client_factory,
            object_store_factory,
            source=source,
            split_config=split_config,
            split=split,
            include_properties=include_properties,
            properties_query=properties_query,
        ),
        read_episode,
        resolved_rank,
        resolved_world_size,
        shuffle=shuffle,
        seed=0 if seed is None else seed,
    )


def read_samples(
    dataset_id: str,
    *,
    version: int,
    anchor: CameraFrames,
    fields: Mapping[str, Latest | Next],
    incomplete: Literal["drop"] = "drop",
    shuffle: bool = True,
    seed: int = 42,
    source: Literal["foxglove", "object_storage"] = "foxglove",
    split_config: DatasetSplit | None = None,
    split: SplitName | None = None,
    properties_query: str | None = None,
    client_factory: ClientFactory | None = None,
    object_store_factory: ObjectStoreFactory | None = None,
    rank: int | None = None,
    world_size: int | None = None,
) -> TorchSampleDataset:
    """Read camera-anchored samples in a reproducible sample order.

    The camera image and each selected field become entries in a sample
    dictionary. Samples missing any required field are dropped before shuffling.
    Install ``foxglove-sdk[torch,video]`` to use this reader.

    Each rank scans the selected episodes during this call to count eligible
    samples and retains episode offsets. For each episode needed by a batch,
    the reader reloads the full field-topic streams and decodes camera frames
    through the last sample requested from that episode. Shuffling across long
    episodes can involve substantial repeated I/O and decoding. With
    ``shuffle=True``, each consuming process holds an 8-byte integer per eligible
    sample in its permutation for the current epoch.
    For a sequential streaming pass, use :func:`read_dataset` with a
    :class:`~foxglove.datasets.samples.SampleSpec` callback.

    :param dataset_id: ID of the dataset.
    :param version: Dataset version number. Use a committed version to ensure all
        ranks index the same episodes.
    :param anchor: Camera topic and output name for the decoded RGB frame.
    :param fields: Output names mapped to Latest or Next field selectors.
    :param incomplete: ``"drop"`` skips frames with missing fields.
    :param shuffle: Permute all eligible samples before partitioning them by rank.
        If false, use episode ID order and camera order within each episode.
        Use DataLoader's default sequential sampler. Call ``set_epoch`` on the
        returned dataset between passes to select a new permutation.
    :param seed: Nonnegative seed shared by all ranks, combined with the epoch.
    :param rank: Distributed rank. If omitted, infer it from ``torch.distributed``.
    :param world_size: Number of ranks. If omitted, infer it from
        ``torch.distributed``. Ranks cover disjoint samples without padding and
        can get different numbers of batches. For distributed training that
        requires equal step counts, compute the minimum ``len(loader)`` across
        ranks and stop every rank after that many batches.
    :param source: Read through Foxglove or directly from indexed object storage,
        as in :func:`read_dataset`. Use spawned DataLoader workers for cloud storage.
    :param split_config: Recording-safe split configuration, as in :func:`read_dataset`.
    :param split: Select the train, validation, or test split.
    :param properties_query: Server-side episode-property filter.
    :param client_factory: Optional API client factory, as in :func:`read_dataset`.
    :param object_store_factory: Optional object store factory, as in :func:`read_dataset`.
    :returns: A map-style PyTorch dataset for the current rank.
    """
    if incomplete != "drop":
        raise ValueError("incomplete must be 'drop'")
    if not isinstance(shuffle, bool):
        raise TypeError("shuffle must be a bool")
    if isinstance(seed, bool) or not isinstance(seed, int):
        raise TypeError("seed must be an integer")
    if seed < 0:
        raise ValueError("seed must be nonnegative")
    resolved_rank, resolved_world_size = _resolve_rank(rank, world_size)
    spec = SampleSpec(anchor, fields)
    return TorchSampleDataset(
        _plan(
            dataset_id,
            version,
            spec.topics,
            client_factory,
            object_store_factory,
            source=source,
            split_config=split_config,
            split=split,
            properties_query=properties_query,
        ),
        spec,
        resolved_rank,
        resolved_world_size,
        shuffle=shuffle,
        seed=seed,
    )
