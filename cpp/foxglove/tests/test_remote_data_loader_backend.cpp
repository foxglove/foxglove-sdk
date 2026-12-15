#include <foxglove/remote_data_loader_backend.hpp>

#include <catch2/catch_test_macros.hpp>
#include <nlohmann/json.hpp>

#include <stdexcept>

namespace rdl = foxglove::remote_data_loader_backend;

TEST_CASE("Remote data loader serializes manifest metadata as an optional object") {
  rdl::Manifest manifest;

  SECTION("Includes the object when present") {
    manifest.metadata_json = R"({"sample_rate_hz":1,"labels":["demo"]})";
    const auto serialized = nlohmann::json::parse(rdl::toJsonString(manifest));

    REQUIRE(serialized.at("metadata") == nlohmann::json::parse(*manifest.metadata_json));
  }

  SECTION("Omits metadata when absent") {
    const auto serialized = nlohmann::json::parse(rdl::toJsonString(manifest));

    REQUIRE_FALSE(serialized.contains("metadata"));
  }

  SECTION("Rejects malformed JSON") {
    manifest.metadata_json = "{";

    REQUIRE_THROWS_AS(rdl::toJsonString(manifest), std::invalid_argument);
  }

  SECTION("Rejects valid JSON that is not an object") {
    manifest.metadata_json = "[1,2]";

    REQUIRE_THROWS_AS(rdl::toJsonString(manifest), std::invalid_argument);
  }
}
