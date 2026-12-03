"""
Writing to an MCAP file must not hold the GIL while blocked on I/O.

Each test runs a large write on the main thread while a ticker thread runs.
If the GIL is held for the duration of the write, the ticker is starved and its
longest gap approaches the duration of the write.
"""

import os
import threading
import time
from pathlib import Path
from typing import Callable

from foxglove import Channel, Context, open_mcap
from foxglove.mcap import MCAPCompression, MCAPWriteOptions, MCAPWriter

PAYLOAD_BYTES = 128 * 1024 * 1024
# Incompressible, so a chunk's compressed buffer is as large as its input.
RANDOM_PAYLOAD = os.urandom(PAYLOAD_BYTES)
TICK_SECONDS = 0.001
# The write must be long enough for a starved ticker to be distinguishable.
MIN_WRITE_SECONDS = 0.02
# A starved ticker has a gap of ~1.0 of the write time; a running one is near 0.
MAX_GAP_FRACTION = 0.5


def _max_gap_during(
    tmp_path: Path,
    *,
    compression: MCAPCompression | None,
    use_chunks: bool,
    prepare: Callable[[MCAPWriter, Channel], None],
    operation: Callable[[MCAPWriter, Channel], None],
) -> tuple[float, float]:
    """Return (longest ticker gap, duration) in seconds around `operation`."""
    context = Context()
    channel = Channel("/test", context=context)
    writer = open_mcap(
        tmp_path / "out.mcap",
        context=context,
        writer_options=MCAPWriteOptions(
            compression=compression, use_chunks=use_chunks, chunk_size=1 << 30
        ),
    )
    prepare(writer, channel)

    stamps: list[float] = []
    stop = threading.Event()

    def ticker() -> None:
        while not stop.is_set():
            stamps.append(time.perf_counter())
            time.sleep(TICK_SECONDS)

    thread = threading.Thread(target=ticker)
    thread.start()
    try:
        time.sleep(0.05)
        start = time.perf_counter()
        operation(writer, channel)
        end = time.perf_counter()
    finally:
        stop.set()
        thread.join()
        writer.close()

    window = [start] + [t for t in stamps if start <= t <= end] + [end]
    gap = max(b - a for a, b in zip(window, window[1:]))
    return gap, end - start


def _nothing(_writer: MCAPWriter, _channel: Channel) -> None:
    pass


def _log_payload(_writer: MCAPWriter, channel: Channel) -> None:
    channel.log(RANDOM_PAYLOAD)


def _assert_gil_released(gap: float, duration: float) -> None:
    assert duration >= MIN_WRITE_SECONDS, "write too fast to measure"
    assert gap < duration * MAX_GAP_FRACTION


def test_log_releases_gil(tmp_path: Path) -> None:
    gap, duration = _max_gap_during(
        tmp_path,
        compression=None,
        use_chunks=False,
        prepare=_nothing,
        operation=_log_payload,
    )
    _assert_gil_released(gap, duration)


def test_flush_releases_gil(tmp_path: Path) -> None:
    gap, duration = _max_gap_during(
        tmp_path,
        compression=MCAPCompression.Zstd,
        use_chunks=True,
        prepare=_log_payload,
        operation=lambda writer, _channel: writer.flush(),
    )
    _assert_gil_released(gap, duration)


def test_close_releases_gil(tmp_path: Path) -> None:
    gap, duration = _max_gap_during(
        tmp_path,
        compression=MCAPCompression.Zstd,
        use_chunks=True,
        prepare=_log_payload,
        operation=lambda writer, _channel: writer.close(),
    )
    _assert_gil_released(gap, duration)


def test_write_metadata_releases_gil(tmp_path: Path) -> None:
    gap, duration = _max_gap_during(
        tmp_path,
        compression=None,
        use_chunks=False,
        prepare=_nothing,
        operation=lambda writer, _channel: writer.write_metadata(
            "big", {"value": "x" * PAYLOAD_BYTES}
        ),
    )
    _assert_gil_released(gap, duration)
