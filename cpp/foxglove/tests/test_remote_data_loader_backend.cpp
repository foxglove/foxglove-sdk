#include <foxglove/remote_data_loader_backend.hpp>

#include <catch2/catch_test_macros.hpp>
#include <nlohmann/json.hpp>

#include <vector>

namespace rdl = foxglove::remote_data_loader_backend;

TEST_CASE("Remote data loader serializes optional named metadata records") {
  rdl::Manifest manifest;

  SECTION("Includes named records with string values when present") {
    manifest.metadata = std::vector<rdl::MetadataRecord>{
      {"Flight", {{"flight_id", "ABC123"}}},
      {"Recorder", {{"sample_rate_hz", "1"}}},
    };
    const auto serialized = nlohmann::json::parse(rdl::toJsonString(manifest));
    const auto expected = nlohmann::json::parse(R"([
      {"name": "Flight", "metadata": {"flight_id": "ABC123"}},
      {"name": "Recorder", "metadata": {"sample_rate_hz": "1"}}
    ])");

    REQUIRE(serialized.at("metadata") == expected);
  }

  SECTION("Omits metadata when absent") {
    const auto serialized = nlohmann::json::parse(rdl::toJsonString(manifest));

    REQUIRE(serialized.count("metadata") == 0);
  }
}
