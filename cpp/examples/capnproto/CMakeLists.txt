cmake_minimum_required(VERSION 3.22)
project(capnp_example LANGUAGES C CXX)

find_package(CapnProto CONFIG REQUIRED)
find_package(foxglove-sdk CONFIG REQUIRED)
foxglove_sdk_add_cpp_library(foxglove_wrapper TYPE STATIC)

set(schemas "${CMAKE_CURRENT_LIST_DIR}/../../../schemas/capnp/foxglove")
set(example "${CMAKE_CURRENT_LIST_DIR}/../../../python/foxglove-sdk-examples/capnproto")
cmake_path(NORMAL_PATH schemas)
cmake_path(NORMAL_PATH example)
set(CAPNPC_SRC_PREFIX "${example}")
# Generate the standard and custom bindings relative to their respective schema roots.
capnp_generate_cpp(custom_sources custom_headers "${example}/telemetry.capnp" "${example}/sensor.capnp")
set(CAPNPC_SRC_PREFIX "${schemas}")
capnp_generate_cpp(standard_sources standard_headers
  "${schemas}/PointCloud.capnp"
  "${schemas}/PackedElementField.capnp"
  "${schemas}/Pose.capnp"
  "${schemas}/Quaternion.capnp"
  "${schemas}/Timestamp.capnp"
  "${schemas}/Vector3.capnp"
)

add_executable(capnp_example main.cpp ${custom_sources} ${standard_sources})
target_compile_features(capnp_example PRIVATE cxx_std_17)
target_include_directories(capnp_example PRIVATE "${CMAKE_CURRENT_BINARY_DIR}")
target_link_libraries(capnp_example PRIVATE foxglove_wrapper CapnProto::capnp)
