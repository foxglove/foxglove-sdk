#include <foxglove/channel.hpp>
#include <foxglove/foxglove.hpp>
#include <foxglove/mcap.hpp>

#include <capnp/message.h>
#include <capnp/serialize.h>

#include <array>
#include <fstream>
#include <iostream>
#include <iterator>
#include <stdexcept>
#include <string>
#include <type_traits>

#include "log.capnp.h"
#include "pointcloud.capnp.h"
#include "telemetry.capnp.h"

static_assert(!std::is_same_v<foxglove::LogLevel, foxglove::LogMessageLevel>);

void check(foxglove::FoxgloveError error) {
  if (error != foxglove::FoxgloveError::Ok) {
    throw std::runtime_error(foxglove::strerror(error));
  }
}

void logMessage(
  const char* topic, const char* root, const std::string& descriptor, capnp::MessageBuilder& message
) {
  std::ifstream input(descriptor, std::ios::binary);
  if (!input) {
    throw std::runtime_error("Cannot open " + descriptor);
  }
  const std::string schemaData((std::istreambuf_iterator<char>(input)), {});
  auto channel = foxglove::RawChannel::create(
    topic,
    "capnproto",
    foxglove::Schema{
      root, "capnproto", reinterpret_cast<const std::byte*>(schemaData.data()), schemaData.size()
    }
  );
  if (!channel.has_value()) {
    check(channel.error());
  }
  const auto words = capnp::messageToFlatArray(message);
  const auto payload = words.asBytes();
  check(channel.value().log(reinterpret_cast<const std::byte*>(payload.begin()), payload.size()));
}

int main(int argc, char** argv) {
  if (argc != 4) {
    std::cerr << "Usage: capnp_example OUTPUT.mcap telemetry.schema pointcloud.schema\n";
    return 1;
  }
  try {
    foxglove::McapWriterOptions options = {};
    options.path = argv[1];
    auto writer = foxglove::McapWriter::create(options);
    if (!writer.has_value()) {
      check(writer.error());
    }

    capnp::MallocMessageBuilder custom(1, capnp::AllocationStrategy::FIXED_SIZE);
    auto reading = custom.initRoot<Telemetry::Reading>();
    reading.initSensor().setName("lidar");
    auto samples = reading.initSamples(3);
    samples.set(0, 1);
    samples.set(1, -2);
    samples.set(2, 3);
    logMessage("/sensor", "telemetry.capnp:Telemetry.Reading", argv[2], custom);

    capnp::MallocMessageBuilder standard;
    auto cloud = standard.initRoot<foxglove::PointCloud>();
    auto timestamp = cloud.initTimestamp();
    timestamp.setSec(123);
    timestamp.setNsec(456);
    cloud.setFrameId("lidar");
    cloud.initPose().initOrientation().setW(1.0);
    cloud.setPointStride(8);
    auto fields = cloud.initFields(2);
    fields[0].setName("x");
    fields[0].setType(foxglove::NumericType::FLOAT32);
    fields[1].setName("y");
    fields[1].setOffset(4);
    fields[1].setType(foxglove::NumericType::FLOAT32);
    const std::array<kj::byte, 8> point{0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0x40};
    cloud.setData(kj::arrayPtr(point.data(), point.size()));
    logMessage("/cloud", "foxglove/pointcloud.capnp:PointCloud", argv[3], standard);

    check(writer.value().close());
  } catch (const std::exception& error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
