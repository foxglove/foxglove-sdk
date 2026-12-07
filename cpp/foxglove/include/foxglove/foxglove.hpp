#pragma once

#include <cstdint>
#include <string_view>

namespace foxglove {

/// @brief The severity level for stderr logging from the SDK.
enum class LogLevel : uint8_t {
  /// Disable logging.
  Off = 0,
  /// Log debug level and higher.
  Debug = 1,
  /// Log informational level and higher.
  Info = 2,
  /// Log warning level and higher.
  Warn = 3,
  /// Log error level and higher.
  Error = 4,
};

/// @brief Initialize SDK logging with the given severity level.
///
/// The SDK logs to stderr. Messages from the SDK below the given level are not logged. Messages
/// from its dependencies are logged at warning level or the given level, whichever is quieter,
/// except for the bundled WebRTC library (target "libwebrtc"), which logs errors at most. Note that
/// this does not affect logging of messages to MCAP or Foxglove.
///
/// This function should be called before other Foxglove initialization to capture output from all
/// components.
///
/// As long as you initialize one logging sink (WebSocket server or MCAP), log level may instead be
/// configured via a `FOXGLOVE_LOG_LEVEL` environment variable, which takes precedence over the
/// given level. It accepts the same directives as env_logger's `RUST_LOG`, e.g. "debug" or
/// "foxglove=debug,libwebrtc=warn". libwebrtc stays at error level unless a directive names it.
///
/// Additionally, you may control whether style characters such as colors are included in log output
/// via the `FOXGLOVE_LOG_STYLE` environment variable. Valid values are "never", "always", and
/// "auto". "auto" will attempt to print styles where supported; this is the default.
///
/// If this method is not called, and neither of the environment variables are set, this logging is
/// disabled.
///
/// @param level The severity level for stderr logging from the SDK.
///
/// @note This is thread-safe, but only the first call to this function will have an effect.
void setLogLevel(LogLevel level);

namespace internal {

/// @cond foxglove_internal
void setLibraryIdentifierPrefix(std::string_view prefix);
/// @endcond

}  // namespace internal

}  // namespace foxglove
