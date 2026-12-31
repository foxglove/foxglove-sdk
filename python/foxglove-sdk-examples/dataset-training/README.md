# Dataset training input

Run either the PyTorch or Ray adapter on a dataset version. The example expects JSON messages on
`/training/measurements` with numeric `speed`, `acceleration`, and `steering` fields.
Episodes whose `quality` property is `rejected` are skipped; both loaders pass
`include_properties=True` so `read_episode` can read `episode.properties`.

Adapt `read_episode` for your own schemas. Install `foxglove-sdk[torch]` for PyTorch
or `foxglove-sdk[torch,ray]` for this example's Ray-to-PyTorch batches. These extras
include the object storage dependencies.

```sh
export FOXGLOVE_API_TOKEN=your-token
uv run main.py --dataset-id ds_123 --version 7 --framework torch
uv run main.py --dataset-id ds_123 --version 7 --framework ray
```

To filter episodes server-side by custom properties before downloading MCAP data
(alongside the `topics` filter in `read_dataset`), pass `--properties-query`:

```sh
uv run main.py --dataset-id ds_123 --version 7 --framework torch \
  --properties-query "quality:approved object_class:bicycle"
uv run main.py --dataset-id ds_123 --version 7 --framework ray \
  --properties-query "quality:approved object_class:bicycle"
```

The default `--source foxglove` downloads through Foxglove. To read original MCAP
objects from customer-managed indexed storage, use `--source object_storage` with either
framework:

```sh
uv run main.py --dataset-id ds_123 --version 7 --framework torch --source object_storage
```

Object storage reads require the API and client to provide recording locations with
`location.scheme` (`s3`, `gs`, or `az`). The SDK selects the cloud filesystem,
discovers and caches S3 bucket regions, and uses the Azure account from the
location. Configure cloud credentials on every worker and grant read access to
the original objects. The Foxglove API token provides dataset metadata access;
cloud credentials provide object access. Object storage reads require immutable
MCAP recordings with summary, chunk, and message indexes and raise an error if they
cannot read the objects.

## Message encodings

This example reads JSON (`jsonschema`), which is decoded by default. For other
encodings, install the matching MCAP decoder package on every worker:

| Schema encoding | Package |
| --- | --- |
| `jsonschema` | included by default |
| `protobuf` | `mcap-protobuf-support` |
| `ros1msg` | `mcap-ros1-support` |
| `ros2msg` | `mcap-ros2-support` |

```sh
pip install mcap-protobuf-support   # example: protobuf recordings
```

If a decoder for an encoding in this table is missing, the error names the
package to install.
