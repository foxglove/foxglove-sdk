#include <foxglove/PointCloud.pb.h>

#include <type_traits>

#define DEBUG 42
#include "Log.capnp.h"
#include "PointCloud.capnp.h"
#undef DEBUG

static_assert(!std::is_same_v<foxglove::PointCloud, foxglove::capnproto::PointCloud>);
static_assert(static_cast<unsigned>(foxglove::capnproto::LogLevel::LOG_LEVEL_DEBUG) == 1);
