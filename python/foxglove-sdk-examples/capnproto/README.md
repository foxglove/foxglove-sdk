# Logging Cap’n Proto messages

Python `Channel`, C++ `RawChannel`, and Rust `ChannelBuilder::build_raw()` accept serialized messages with a custom schema. All three accept Cap’n Proto in the same way. These examples record a custom `Telemetry.Reading` and a standard Foxglove `PointCloud`.

## Compile the schemas

Install the [Cap’n Proto compiler and standard schemas](https://capnproto.org/install.html). From the SDK repository root, compile one `CodeGeneratorRequest` per root schema. The compiler includes each root’s imported types.

```sh
capnp compile --src-prefix=python/foxglove-sdk-examples/capnproto -o- \
  python/foxglove-sdk-examples/capnproto/telemetry.capnp > telemetry.schema
capnp compile --src-prefix=schemas/capnp -o- \
  schemas/capnp/foxglove/PointCloud.capnp > pointcloud.schema
```

Set the schema and message encodings to `capnproto`. Pass the compiler’s binary output as the schema data. The schema name must exactly match the root struct’s `displayName` in that output. The commands above produce `telemetry.capnp:Telemetry.Reading` and `foxglove/PointCloud.capnp:PointCloud`. Use the same `--src-prefix` across builds to keep the names stable. To inspect a root name, run `capnp decode /path/to/include/capnp/schema.capnp CodeGeneratorRequest < telemetry.schema` and find the struct in `nodes`. [MCAP registry](https://mcap.dev/spec/registry#capnproto)

Serialize each message as one unpacked, stream-framed message. The framing includes the segment table, so the same logging calls also work with multisegment messages. The transport treats payloads as opaque bytes. The caller supplies the compiled schema and selects the correct root and framing.

## Run the examples

**Python** uses `pycapnp` to load `.capnp` files at runtime. The example invokes `capnp compile` itself, so you can run it without compiling the descriptors by hand.

```sh
python -m pip install foxglove-sdk pycapnp
python python/foxglove-sdk-examples/capnproto/record.py python.mcap
```

**C++** generates bindings with `capnp compile -oc++` through CMake. The generated standard types use the `foxglove::capnproto` namespace. Generated enum values carry the enum name as a prefix, as in `LogLevel::LOG_LEVEL_DEBUG`, to avoid macro collisions. Set `FOXGLOVE_DIST` to a [C++ SDK distribution](../../../cpp/README.md#consuming-the-dist-via-cmake) built for your platform. If Cap’n Proto is installed in a nonstandard location, add its installation prefix to `CMAKE_PREFIX_PATH` as well.

```sh
cmake -S cpp/examples/capnproto -B build/capnp-example -DCMAKE_PREFIX_PATH="$FOXGLOVE_DIST"
cmake --build build/capnp-example
build/capnp-example/capnp_example cpp.mcap telemetry.schema pointcloud.schema
```

**Rust** generates bindings with `capnpc` in the example’s build script. The example has its own Cargo workspace and dependencies.

```sh
cargo run --locked --manifest-path rust/examples/capnproto/Cargo.toml -- \
  rust.mcap telemetry.schema pointcloud.schema
```

Use a `McapWriter` (or `open_mcap` in Python) to record. To stream the same channels, start the SDK’s WebSocket server in the same context as the channels and log after the client subscribes. The SDK advertises the binary schema as base64 and sends the payload unchanged. Foxglove supports Cap’n Proto inspection during MCAP playback. Live Viz decoding and recognition of standard Cap’n Proto types by specialized panels require app support. [Foxglove playback documentation](https://docs.foxglove.dev/docs/getting-started/custom/custom-schema-encodings#capn-proto)

## Standard schema generation

The sources under [`schemas/capnp/foxglove`](../../../schemas/capnp/foxglove/) are generated from the same [schema definitions](../../../typescript/schemas/src/internal/schemas.ts) as the other encodings. Use the sources from your SDK revision to compile descriptors and bindings. Standard messages use the same raw-channel API as custom messages. The regular SDK message classes and typed channels keep their existing encodings.

Field names follow Cap’n Proto casing rules. Optional pointer fields use null for absence. Optional floating-point fields without a declared default use `nan` to indicate absence, matching the ROS schemas. Other optional scalars use a nullable struct with a `value` field. Generated comments document fixed lengths, which Cap’n Proto `List` does not enforce.

Run `make generate` after changing the shared definitions. Ordinals start at zero and follow field order, skipping values reserved by `capnpOrdinal` overrides. Append new fields and preserve the names, ordinals, types, and defaults of published fields. Each standard filename matches its type name. The file ID is derived from the canonical Foxglove type name, and Cap’n Proto derives struct and enum IDs from the file ID and declaration name. Keep published paths and declaration names stable for MCAP readers.

## Verify a recording

Use an SDK build from this checkout to run the WebSocket checks. The SDK can be built from the Python source directory with the [Python SDK build prerequisites](../../foxglove-sdk/README.md).

```sh
python -m pip install ./python/foxglove-sdk pycapnp mcap pytest websockets
python -m pytest python/foxglove-sdk-examples/capnproto/test_recordings.py
python python/foxglove-sdk-examples/capnproto/test_recordings.py python.mcap cpp.mcap rust.mcap
```
