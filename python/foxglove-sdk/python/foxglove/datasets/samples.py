"""Camera-anchored training samples for dataset readers.

Requires ``foxglove-sdk[video]``.
"""

from __future__ import annotations

from bisect import bisect_right
from collections.abc import Mapping
from contextlib import closing
from dataclasses import dataclass
from datetime import timedelta
from typing import TYPE_CHECKING, Literal

if TYPE_CHECKING:
    from collections.abc import Generator

    from numpy.typing import NDArray

    from .reader import EpisodeReader


@dataclass(frozen=True)
class CameraFrames:
    """Anchor one sample at each decoded RGB H.264 camera frame.

    ``clock`` is the MCAP log time. The image is a uint8 array with shape
    ``[height, width, 3]`` and appears under the given ``output`` key.
    """

    topic: str
    clock: Literal["log_time"] = "log_time"
    output: str = "image"

    def __post_init__(self) -> None:
        if not self.topic or not self.output:
            raise ValueError("CameraFrames topic and output must be nonempty")
        if self.clock != "log_time":
            raise ValueError("CameraFrames clock must be 'log_time'")


@dataclass(frozen=True)
class Latest:
    """Read a field from the latest message at or before the camera frame.

    The message must be at most ``max_age`` earlier than the frame. ``field``
    is a dot-separated path through the decoded message. The result is a
    NumPy array of the given ``dtype``.
    """

    topic: str
    field: str
    max_age: timedelta
    dtype: str = "float32"

    def __post_init__(self) -> None:
        _validate_field(self.topic, self.field, self.dtype)
        if not isinstance(self.max_age, timedelta):
            raise TypeError("Latest max_age must be a datetime.timedelta")
        if self.max_age < timedelta(0):
            raise ValueError("Latest max_age must be nonnegative")


@dataclass(frozen=True)
class Next:
    """Stack a field from the first ``count`` messages after the camera frame.

    ``after`` is exclusive of messages with the same log time as the frame.
    ``field`` is a dot-separated path through the decoded message. The result
    is a NumPy array with the given ``dtype`` and a leading axis of length
    ``count``.
    """

    topic: str
    field: str
    count: int
    after: Literal["exclusive"] = "exclusive"
    dtype: str = "float32"

    def __post_init__(self) -> None:
        _validate_field(self.topic, self.field, self.dtype)
        if type(self.count) is not int or self.count < 1:
            raise ValueError("Next count must be a positive integer")
        if self.after != "exclusive":
            raise ValueError("Next after must be 'exclusive'")


def _validate_field(topic: str, field: str, dtype: str) -> None:
    import numpy as np

    if not topic or not all(field.split(".")):
        raise ValueError("A field selector requires a topic and a nonempty field path")
    if np.dtype(dtype).kind not in "biufc":
        raise ValueError("A field selector requires a numeric or boolean dtype")


def _read_field(payload: object, path: tuple[str, ...]) -> object:
    value = payload
    for part in path:
        try:
            value = value[part] if isinstance(value, Mapping) else getattr(value, part)
        except (KeyError, AttributeError):
            return None
    return value


@dataclass(frozen=True, init=False)
class SampleSpec:
    """A pickleable episode callback that aligns messages in MCAP log time.

    Selectors only use messages within the episode window. A camera frame is
    skipped if any requested value or future message is missing or too old.
    At duplicate log times, Latest uses the final message in stream order and
    Next preserves stream order.

    The callback reads the field topics together, retaining their selected
    values for one episode. It then streams the camera topic with the H.264
    decoder's default lookback to initialize decoding.
    """

    anchor: CameraFrames
    _fields: tuple[tuple[str, Latest | Next], ...]

    def __init__(
        self, anchor: CameraFrames, fields: Mapping[str, Latest | Next]
    ) -> None:
        if not isinstance(anchor, CameraFrames):
            raise TypeError("SampleSpec anchor must be CameraFrames")
        if not all(isinstance(name, str) and name for name in fields):
            raise ValueError("SampleSpec field names must be nonempty strings")
        if anchor.output in fields:
            raise ValueError(
                f"SampleSpec field name {anchor.output!r} matches the camera output"
            )
        if not all(
            isinstance(selector, (Latest, Next)) for selector in fields.values()
        ):
            raise TypeError("SampleSpec fields must use Latest or Next selectors")
        object.__setattr__(self, "anchor", anchor)
        object.__setattr__(self, "_fields", tuple(fields.items()))

    @property
    def topics(self) -> tuple[str, ...]:
        """Selected topics to pass to a dataset reader."""
        return tuple(
            dict.fromkeys((self.anchor.topic, *(s.topic for _, s in self._fields)))
        )

    def __call__(
        self, episode: EpisodeReader
    ) -> Generator[dict[str, NDArray], None, None]:
        import numpy as np

        from .video import decode_h264

        times: dict[str, list[int]] = {}
        values: dict[str, list[NDArray | None]] = {}
        field_paths: dict[str, list[tuple[str, tuple[str, ...], str]]] = {}
        max_ages: dict[str, int] = {}
        for name, selector in self._fields:
            times.setdefault(selector.topic, [])
            values[name] = []
            field_paths.setdefault(selector.topic, []).append(
                (name, tuple(selector.field.split(".")), selector.dtype)
            )
            if isinstance(selector, Latest):
                max_ages[name] = (selector.max_age // timedelta(microseconds=1)) * 1000

        if times:
            with closing(episode.iter_messages(topics=tuple(times))) as messages:
                for _, channel, message, decoded in messages:
                    times[channel.topic].append(message.log_time)
                    for name, path, dtype in field_paths[channel.topic]:
                        value = _read_field(decoded, path)
                        values[name].append(
                            None if value is None else np.array(value, dtype=dtype)
                        )

        with closing(decode_h264(episode, topic=self.anchor.topic)) as frames:
            for frame in frames:
                sample = {self.anchor.output: frame["image"]}
                time = frame["log_time_ns"]
                for name, selector in self._fields:
                    topic_times = times[selector.topic]
                    index = bisect_right(topic_times, time)
                    if isinstance(selector, Latest):
                        if index == 0 or time - topic_times[index - 1] > max_ages[name]:
                            break
                        latest = values[name][index - 1]
                        if latest is None:
                            break
                        sample[name] = latest.copy()
                    else:
                        future = values[name][index : index + selector.count]
                        if len(future) != selector.count or any(
                            value is None for value in future
                        ):
                            break
                        sample[name] = np.stack(future)
                else:
                    yield sample
