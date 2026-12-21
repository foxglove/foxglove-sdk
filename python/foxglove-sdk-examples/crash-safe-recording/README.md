# Crash-safe recording

An example from the Foxglove SDK.

Log messages to an MCAP file, calling `MCAPWriter.flush()` once a second, so that a crashed or
killed process loses only about the last second of data. By default, this example records for 3
seconds to a new file named "output.mcap" and errors if the file already exists.

## Usage

This example uses [uv](https://docs.astral.sh/uv/).

```bash
uv run python main.py --seconds 30
```

## Recovering a file

If the process dies before the writer is closed, the file is missing its closing records. Rebuild
it with the [MCAP CLI](https://mcap.dev/guides/cli) before opening it:

```bash
mcap recover output.mcap -o recovered.mcap
```

`mcap recover` reports that the recovery was lossy and exits with a non-zero status when it had to
discard an unfinished record. The output file still contains everything up to that point.

## Limits

- A shorter `--flush-interval` loses less data, but makes smaller chunks, which compress less well.
- `flush()` does not sync the file to disk, so a power cut can still lose more than the interval.
