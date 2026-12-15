# foxglove_bridge

High performance ROS 2 WebSocket bridge using the Foxglove SDK, written in C++.

> [!NOTE]
> The version of `foxglove_bridge` in this repo does not support ROS 1. If you are a ROS 1 user, you can find the source code for the legacy version of `foxglove_bridge` in the [ROS 1 foxglove_bridge repo](https://github.com/foxglove/ros-foxglove-bridge).

## Motivation

Live debugging of ROS systems has traditionally relied on running ROS tooling such as rviz. This requires either a GUI and connected peripherals on the robot, or replicating the same ROS environment on a network-connected development machine including the same version of ROS, all custom message definitions, etc. To overcome this limitation and allow remote debugging from web tooling or non-ROS systems, rosbridge was developed. However, rosbridge suffers from performance problems with high frequency topics and/or large messages, and the protocol does not support full visibility into ROS systems such as interacting with parameters or seeing the full graph of publishers and subscribers.

The `foxglove_bridge` uses the **Foxglove SDK** (this repo!), a similar protocol to rosbridge but with the ability to support additional schema formats such as ROS 2 `.msg` and ROS 2 `.idl`, parameters, graph introspection, and non-ROS systems. The bridge is written in C++ and designed for high performance with low overhead to minimize the impact to your robot stack.

## Install

### Install using apt

You can install `foxglove_bridge` using `apt` from the official ROS package channels for any currently supported ROS 2 distribution, as well as ROS Rolling.

```bash
sudo apt install ros-$ROS_DISTRO-foxglove-bridge
```

Note that packages coming from the ROS channels are updated less frequently than this repository. For the latest set of features, consider [building from source](#build-from-source) or [installing using Docker](#install-using-docker).

### Install using Docker

Docker images are built and published to our public Docker image registry for your convenience.

> [!NOTE]
> We currently only provide Docker builds targeted to the `linux/amd64` platform.

Images can be pulled with

```bash
docker pull us-central1-docker.pkg.dev/foxglove-images/images/foxglove_bridge:<tag>
```

where `<tag>` takes the form of:

```
ros-<ROS distro>-<package version>
```

For example, if you wanted to pull an image based on ROS Kilted and package version v3.2.1:

```bash
docker pull us-central1-docker.pkg.dev/foxglove-images/images/foxglove_bridge:ros-kilted-v3.2.1
```

### Build from source

#### Getting the sources

Clone this repo from GitHub and `cd` to the local ROS workspace:

```bash
git clone https://github.com/foxglove/foxglove-sdk
cd foxglove-sdk/ros
```

All commands in this README hereafter assume you're in the `/ros` subdirectory relative to the repository's root.

#### Build using your ROS environment

Make sure you have ROS installed and your setup files are sourced. Then build:

```bash
make
```

#### Build using Docker

You can also build the bridge using a ROS environment within a Docker container:

```bash
# You can also append your preferred ROS 2 distro codename (e.g. make docker-build-jazzy). If omitted, ROS 'rolling' is used.
make docker-build
```

The built ROS workspace will be written to `/ros` in your `foxglove-sdk` directory.

## Running the bridge

To run the bridge node, it is recommended to use the provided launch file.

If `foxglove_bridge` was built outside your ROS workspace, you need to source the local setup files so ROS 2 can find it:

```bash
source install/local_setup.bash
```

Once ROS is aware of the `foxglove_bridge` package, you can launch the bridge process:

```bash
ros2 launch foxglove_bridge foxglove_bridge_launch.xml port:=8765
```

You can also add `foxglove_bridge` to an existing launch file:

```xml
<launch>
  <!-- Including in another launch file -->
  <include file="$(find-pkg-share foxglove_bridge)/launch/foxglove_bridge_launch.xml">
    <arg name="port" value="8765"/>
    <!-- ... other arguments ... -->
  </include>
</launch>
```

### Configuration

Parameters are provided to configure the behavior of the bridge. These parameters must be set at initialization through a launch file or the command line, they cannot be modified at runtime.

- **port**: The TCP port to bind the WebSocket server to. Must be a valid TCP port number, or 0 to use a random port. Defaults to `8765`.
- **address**: The host address to bind the WebSocket server to. Defaults to `0.0.0.0`, listening on all interfaces by default. Change this to `127.0.0.1` (or `::1` for IPv6) to only accept connections from the local machine.
- **topic_whitelist**: List of regular expressions ([ECMAScript grammar](https://en.cppreference.com/w/cpp/regex/ecmascript)) of whitelisted topic names. Defaults to `[".*"]`.
- **service_whitelist**: List of regular expressions ([ECMAScript grammar](https://en.cppreference.com/w/cpp/regex/ecmascript)) of whitelisted service names. Defaults to `[".*"]`.
- **param_whitelist**: List of regular expressions ([ECMAScript grammar](https://en.cppreference.com/w/cpp/regex/ecmascript)) of whitelisted parameter names. Defaults to `[".*"]`.
- **client_topic_whitelist**: List of regular expressions ([ECMAScript grammar](https://en.cppreference.com/w/cpp/regex/ecmascript)) of whitelisted client-published topic names, matched against the fully qualified topic name (e.g. `/cmd_vel`). Client advertisements for other topics are rejected with an error status. Defaults to `[".*"]`.
- **capabilities**: List of supported server capabilities. Defaults to `[clientPublish,parameters,parametersSubscribe,services,connectionGraph,assets]`.
- **asset_uri_allowlist**: List of regular expressions ([ECMAScript grammar](https://en.cppreference.com/w/cpp/regex/ecmascript)) of allowed asset URIs. Uses the [resource_retriever](https://index.ros.org/p/resource_retriever/github-ros-resource_retriever) to resolve `package://`, `file://` or `http(s)://` URIs. Note that this list should be carefully configured such that no confidential files are accidentally exposed over the websocket connection. As an extra security measure, URIs containing two consecutive dots (`..`) are disallowed as they could be used to construct URIs that would allow retrieval of confidential files if the allowlist is not configured strict enough (e.g. `package://<pkg_name>/../../../secret.txt`). Defaults to `["^package://(?:[-\w%]+/)*[-\w%]+\.(?:dae|fbx|glb|gltf|jpeg|jpg|mtl|obj|png|stl|tif|tiff|urdf|webp|xacro)$"]`.
- **num_threads**: The number of threads to use for the ROS node executor. This controls the number of subscriptions that can be processed in parallel. 0 means one thread per CPU core. Defaults to `0`.
- **min_qos_depth**: Minimum depth used for the QoS profile of subscriptions. Defaults to `1`. This is to set a lower limit for a subscriber's QoS depth which is computed by summing up depths of all publishers. See also [#208](https://github.com/foxglove/ros-foxglove-bridge/issues/208).
- **max_qos_depth**: Maximum depth used for the QoS profile of subscriptions. Defaults to `25`.
- **best_effort_qos_topic_whitelist**: List of regular expressions (ECMAScript) for topics that should be forced to use 'best_effort' QoS. Unmatched topics will use 'reliable' QoS if ALL publishers are 'reliable', 'best_effort' if any publishers are 'best_effort'. Defaults to `["(?!)"]` (match nothing).
- **include_hidden**: Include hidden topics and services. Defaults to `false`.
- **disable_load_message**: Do not publish as loaned message when publishing a client message. Defaults to `true`.
- **ignore_unresponsive_param_nodes**: Avoid requesting parameters from previously unresponsive nodes. Defaults to `true`.
- **tls**: Enable TLS/WebSocket Secure (WSS). Defaults to `false`.
- **certfile**: Path to an X.509 certificate used for WSS. **Must be supplied if `tls` is set to `true`.**
- **keyfile**: Path to the PEM-encoded PKCS#8 private key used to generate `certfile`. **Must be supplied if `tls` is set to `true`.**
- **use_sim_time**: Use the `/clock` topic as a time source. Defaults to `false`.
- **sysinfo**: Publish process and system statistics (CPU, memory, etc.) on a channel. Defaults to `true`.
- **sysinfo_topic**: Topic name for system info messages. Defaults to `/foxglove_bridge/sysinfo`.
- **sysinfo_refresh_interval**: Refresh interval for system info messages in milliseconds. Minimum 200ms. Defaults to `500`.
- **message_backlog_size**: Maximum number of outgoing messages to buffer per connected WebSocket client or remote access gateway participant. The WebSocket server drops the oldest data-plane message on overflow and disconnects clients whose control-plane queue fills. The remote access gateway disconnects participants whose queue fills. Defaults to `1024`.
- **channel_source_plugins**: Names of channel source plugin instances to load. See [Channel source plugins](#channel-source-plugins). Defaults to `[]`.
- **remote_access**: Enable the remote access gateway, allowing the bridge to be reached through Foxglove's platform without exposing a port on the device. Requires the bridge to be built with `FOXGLOVE_BRIDGE_REMOTE_ACCESS=ON` (the default for our published Docker images). Defaults to `false`.
- **device_token**: Foxglove device token used to authenticate with the Foxglove platform when `remote_access` is enabled. If empty, the bridge falls back to the `FOXGLOVE_DEVICE_TOKEN` environment variable, which is preferred: a token passed as a parameter is readable by other nodes via the ROS 2 parameter services, while the environment variable is only visible to the bridge process.
- **video_encoder**: Preferred backend for encoding published video tracks when `remote_access` is enabled: one of `auto`, `software`, `hardware`, `nvenc`, `vaapi`, `videotoolbox`. With `auto` (the default) the SDK chooses the backend and honors the `FOXGLOVE_VIDEO_ENCODER` environment variable. If the requested backend is unavailable on the host, the SDK falls back to another compatible encoder.
- **max_data_track_message_size**: Maximum size, in bytes, of a lossy data-track message sent by the remote access gateway when `remote_access` is enabled. Larger messages are dropped before publishing, with a throttled warning, so one high-bandwidth channel cannot starve the others. Must be at least `1200` (one data-channel packet). Defaults to `102400` (100 KiB).
- **video_transcode_topic_denylist**: List of regular expressions ([ECMAScript grammar](https://en.cppreference.com/w/cpp/regex/ecmascript)) of topic names delivered as data over remote access instead of being transcoded to video. Use this for image topics whose pixel values must not pass through lossy video, such as compressed depth maps. Defaults to `[".*/compressedDepth"]`, matching the `compressed_depth_image_transport` `/compressedDepth` suffix.
- **point_cloud_compression_topic_denylist**: List of regular expressions ([ECMAScript grammar](https://en.cppreference.com/w/cpp/regex/ecmascript)) of topic names delivered with their original schema over remote access instead of being transparently Draco-compressed. Use this for point cloud topics whose exact values or point order must be preserved, since the default compression is lossy (kd-tree encoding with positions quantized to 12 bits, which also reorders points). Defaults to `[]` (all compressible point cloud topics are compressed); the launch file defaults this argument to `['(?!)']`, a never-matching pattern, because an empty array cannot be passed as a string array through a launch file. Compression applies to `sensor_msgs/msg/PointCloud2` topics and to channels carrying protobuf-encoded `foxglove.PointCloud` messages. Channels classified as Reliable skip compression automatically and deliver the raw point cloud on the control bytestream.
- **point_cloud_compression_quantization_bits**: Quantization bits for point cloud positions when they are transparently Draco-compressed over remote access, between `1` and `30`. Fewer bits compress smaller but quantize coarser: the quantization step is the cloud's position range divided by 2^bits, so e.g. a cloud spanning 100 m at the default of `12` bits resolves to about 2.4 cm. Defaults to `12`, matching the SDK default. Applies to every compressed point cloud topic; use `point_cloud_compression_topic_denylist` to opt topics out of compression entirely.
- **point_cloud_compression_method**: Draco encoding method for point clouds that are transparently compressed over remote access: `kd-tree` or `sequential`. `kd-tree` (the default, matching the SDK default) gives the best compression ratio but reorders points. `sequential` preserves point order, at a lower compression ratio. Under both methods, float64 fields are narrowed to float32, and positions and float32 fields are quantized to `point_cloud_compression_quantization_bits`. Applies to every compressed point cloud topic; use `point_cloud_compression_topic_denylist` for topics whose exact values must be preserved.

#### Capabilities

The `capabilities` parameter can accept one or more of the following values.

- `clientPublish`: Allow clients to advertise channels to send data messages to the server
- `parameters`: Allow clients to get & set parameters
- `parametersSubscribe`: Allow clients to subscribe to parameter changes
- `services`: Allow clients to call services
- `connectionGraph`: Allow clients to subscribe to updates to the connection graph
- `assets`: Allow clients to fetch assets

The bridge also advertises the `time` capability automatically when `use_sim_time` is `true`, and then forwards `/clock` to WebSocket clients so panels like the 3D panel follow simulation time instead of wall time. Remote access clients do not get simulation time.

### Channel source plugins

Channel source plugins serve data that does not come from ROS, such as a shared-memory transport or a hardware SDK, over the bridge's WebSocket server and remote access gateway, next to the ROS topics.

> [!NOTE]
> Channel source plugins are experimental. The interface may change in any release, and a plugin must be built against the foxglove_bridge version that loads it.

A plugin is a [pluginlib](https://docs.ros.org/en/jazzy/Tutorials/Beginner-Client-Libraries/Pluginlib.html) class deriving from `foxglove_bridge::ChannelSourcePlugin` ([`channel_source_plugin.hpp`](include/foxglove_bridge/channel_source_plugin.hpp)). In `initialize()` it creates SDK channels on the bridge's context, and it logs to them until `shutdown()`.

```cpp
class MyChannelSource : public foxglove_bridge::ChannelSourcePlugin {
public:
  void initialize(rclcpp::Node& node, const std::string& name,
                  const foxglove::Context& context) override {
    auto topic = node.declare_parameter<std::string>(name + ".topic", "/my_source");
    auto channel = foxglove::RawChannel::create(topic, "json", std::nullopt, context);
    if (!channel.has_value()) {
      throw std::runtime_error(foxglove::strerror(channel.error()));
    }
    _channel.emplace(std::move(channel.value()));
    // Start receiving data, and log it with _channel->log(data, size, node.now().nanoseconds()).
  }

  void shutdown() override {
    // Stop all threads and callbacks. No logging may happen after this returns.
  }

private:
  std::optional<foxglove::RawChannel> _channel;
};

PLUGINLIB_EXPORT_CLASS(MyChannelSource, foxglove_bridge::ChannelSourcePlugin)
```

Link the plugin against `foxglove_bridge::plugin_api`, export its plugin description for `foxglove_bridge`, and depend on the exact release in `package.xml` (`<depend version_eq="X.Y.Z">foxglove_bridge</depend>`).

```cmake
find_package(foxglove_bridge REQUIRED)
find_package(pluginlib REQUIRED)
add_library(my_channel_source SHARED src/my_channel_source.cpp)
target_link_libraries(my_channel_source foxglove_bridge::plugin_api pluginlib::pluginlib)
pluginlib_export_plugin_description_file(foxglove_bridge plugins.xml)
install(TARGETS my_channel_source LIBRARY DESTINATION lib)
```

```xml
<library path="my_channel_source">
  <class type="MyChannelSource" base_class_type="foxglove_bridge::ChannelSourcePlugin" />
</library>
```

Instances are listed in `channel_source_plugins`, and each reads its parameters under its name. An instance that fails to load is logged and skipped.

```yaml
/**:
  ros__parameters:
    channel_source_plugins: ["my_source"]
    my_source:
      plugin: "MyChannelSource"
```

Plugins run in the bridge process:

- A crashing plugin takes the bridge down.
- Plugin callbacks on the node share the bridge's default callback group. Use a separate one for anything that may block.
- A plugin channel must not be identical (topic, encoding, schema and metadata) to a ROS topic's channel, since the bridge would then share it. `topic_whitelist` does not apply to plugin channels.

### Diagnostic topics

If `publish_client_count` is set to `true`, foxglove_bridge publishes the number of currently connected clients to the topic `/foxglove_bridge/client_count`.

If `sysinfo` is set to `true` (the default), foxglove_bridge publishes process and system statistics to the topic configured by `sysinfo_topic` (default `/foxglove_bridge/sysinfo`).

## For developers

### Building with local SDK changes

After making SDK changes, re-build the SDK and stage it into the `cpp/dist`
layout that the bridge consumes:

```bash
make -C .. -f Container.mk build-cpp-dist  # Build SDK in your local environment
# OR
make -C .. build-cpp-dist                  # Use Docker for SDK build
```

The build commands above for end users pull a pre-built Foxglove SDK binary release from GitHub and link against it when building. This
is convenient because they don't need to have all of the prerequisites required for building the Foxglove SDK installed
locally, but it also means that local changes you make to the SDK won't be reflected in your `foxglove_bridge` builds.

A `make` flag is provided to customize how `foxglove_bridge` satisfies its Foxglove SDK dependency:

- `FOXGLOVE_CPP_SDK_DIR`: Absolute path to a `cpp/dist`-style SDK directory (produced by `make build-cpp-dist`). When set, the build links against the SDK at that path instead of downloading the released artifacts from GitHub. Unset by default.

To rebuild the bridge with your locally re-built Foxglove SDK:

```bash
make FOXGLOVE_CPP_SDK_DIR=$(realpath ../cpp/dist)
```

If you want to build the bridge using Docker:

```bash
make FOXGLOVE_CPP_SDK_DIR=/sdk/cpp/dist docker-build

# Or to optionally target a specific ROS distro
# make FOXGLOVE_CPP_SDK_DIR=/sdk/cpp/dist docker-build-<distro codename>
```

### Running tests

`foxglove_bridge` unit tests can be run after `foxglove_bridge` is built:

```bash
make test
```

Tests can also be run under Docker (again, assuming you've already followed the instructions above to build the bridge):

```bash
make docker-test
# Or to optionally target a specific ROS distro
# make docker-test-<distro codename>
```

## Clients

[Foxglove](https://foxglove.dev/) connects to foxglove_bridge for live robotics visualization.

## License

`foxglove_bridge` is released with a MIT license. For full terms and conditions, see the [LICENSE](../../../LICENSE) file.
