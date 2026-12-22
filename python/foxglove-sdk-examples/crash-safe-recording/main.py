"""
Record to MCAP so that a crashed or killed process loses only the last moments of data.

Messages are written in chunks, and a chunk which is still open when the process dies can't be
read back. MCAPWriter.flush() finishes the current chunk and flushes the file, so calling it
periodically limits how much can be lost.

This protects against the process dying. It does not protect against power loss, because
flush() does not ask the operating system to sync the file to disk.
"""

import argparse
import math
import time

import foxglove

parser = argparse.ArgumentParser()
parser.add_argument("--path", type=str, default="output.mcap")
parser.add_argument("--seconds", type=float, default=3.0, help="how long to record")
parser.add_argument(
    "--flush-interval",
    type=float,
    default=1.0,
    help="seconds between flushes; about this much data can be lost",
)
args = parser.parse_args()


def main() -> None:
    with foxglove.open_mcap(args.path) as writer:
        start = time.monotonic()
        last_flush = start

        while (now := time.monotonic()) - start < args.seconds:
            foxglove.log("/signal", {"value": math.sin(now - start)})

            if now - last_flush >= args.flush_interval:
                writer.flush()
                last_flush = now

            time.sleep(0.02)


if __name__ == "__main__":
    main()
