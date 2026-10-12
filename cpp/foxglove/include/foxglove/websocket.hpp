#pragma once

#include <foxglove/channel.hpp>
#include <foxglove/connection_graph.hpp>
#include <foxglove/context.hpp>
#include <foxglove/error.hpp>
#include <foxglove/fetch_asset.hpp>
#include <foxglove/parameter.hpp>
#include <foxglove/parameter_handler.hpp>
#include <foxglove/playback_control_request.hpp>
#include <foxglove/playback_state.hpp>
#include <foxglove/service.hpp>

#include <chrono>
#include <cstdint>
#include <functional>
#include <memory>
#include <optional>
#include <string>

// The C API declares this as an unscoped enum, so it cannot be an enum class here.
// NOLINTNEXTLINE(cppcoreguidelines-use-enum-class)
enum foxglove_error : uint8_t;
struct foxglove_websocket_server;
struct foxglove_connection_graph;
struct foxglove_client;

namespace foxglove {

/// @brief A channel advertised by a client.
struct ClientChannel {
  /// @brief The ID of the channel.
  uint32_t id;
  /// @brief The topic of the channel.
  std::string_view topic;
  /// @brief The encoding of the channel.
  std::string_view encoding;
  /// @brief The name of the schema of the channel.
  std::string_view schema_name;
  /// @brief The encoding of the schema of the channel.
  std::string_view schema_encoding;
  /// @brief The schema of the channel.
  const std::byte* schema;
  /// @brief The length of the schema of the channel.
  size_t schema_len;
};

/// @brief A client connected to the server.
struct ClientMetadata {
  /// @brief The ID of the client.
  uint32_t id{};
  /// @brief The sink ID associated with the client.
  std::optional<uint64_t> sink_id;
};

/// @brief The capabilities of a WebSocket server.
///
/// A server may advertise certain capabilities to clients and provide related functionality
/// in WebSocketServerCallbacks.
enum class WebSocketServerCapabilities : uint8_t {
  /// No capabilities.
  None = 0,
  /// Allow clients to advertise channels to send data messages to the server.
  ClientPublish = 1 << 0,
  /// Allow clients to subscribe to connection graph updates
  ConnectionGraph = 1 << 1,
  /// Allow clients to get & set parameters.
  Parameters = 1 << 2,
  /// Inform clients about the latest server time.
  ///
  /// This allows accelerated, slowed, or stepped control over the progress of time. If the
  /// server publishes time data, then timestamps of published messages must originate from the
  /// same time source.
  Time = 1 << 3,
  /// Allow clients to call services.
  Services = 1 << 4,
  /// Allow clients to request assets. If you supply an asset handler to the
  /// server, this capability will be advertised automatically.
  Assets = 1 << 5,
  /// Indicates that the server is capable of responding to playback control requests from
  /// controls in the Foxglove app. This requires the server to specify the `playback_time_range`
  /// field in its `WebSocketServerOptions`.
  PlaybackControl = 1 << 6,
};

/// @brief Level indicator for a server status message.
enum class WebSocketServerStatusLevel : uint8_t {
  /// Info level.
  Info = 0,
  /// Warning level.
  Warning = 1,
  /// Error level.
  Error = 2,
};

/// @brief Combine two capabilities.
inline WebSocketServerCapabilities operator|(
  WebSocketServerCapabilities a, WebSocketServerCapabilities b
) {
  // We have to disable the EnumCastOutOfRange check here since the current version of
  // clang-analyzer doesn't yet support exempting enums marked as bitflags. See:
  // https://github.com/llvm/llvm-project/issues/76208
  // NOLINTNEXTLINE(clang-analyzer-optin.core.EnumCastOutOfRange)
  return WebSocketServerCapabilities(uint8_t(a) | uint8_t(b));
}

/// @brief Check if a capability is set.
inline WebSocketServerCapabilities operator&(
  WebSocketServerCapabilities a, WebSocketServerCapabilities b
) {
  return WebSocketServerCapabilities(uint8_t(a) & uint8_t(b));
}

/// @brief The callback interface for a WebSocket server.
///
/// These methods are invoked from the client's main poll loop and must be as low-latency as
/// possible.
///
/// @note These callbacks may be invoked concurrently from multiple threads.
/// You must synchronize access to your mutable internal state or shared resources.
// Suppress -Wdeprecated-declarations for synthesized special members; the
// field-level [[deprecated]] still warns on direct use.
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
#elif defined(_MSC_VER)
#pragma warning(push)
#pragma warning(disable : 4996)
#endif
struct WebSocketServerCallbacks {
  /// @brief Callback invoked when a client subscribes to a channel.
  ///
  /// Only invoked if the channel is associated with the server and isn't already subscribed to by
  /// the client.
  std::function<void(uint64_t channel_id, const ClientMetadata& client_metadata)> onSubscribe;

  /// @brief Callback invoked when a client unsubscribes from a channel.
  ///
  /// Also invoked when a subscribed channel is removed from the server.
  /// Only invoked for channels that had an active subscription from the client.
  std::function<void(uint64_t channel_id, const ClientMetadata& client_metadata)> onUnsubscribe;

  /// @brief Callback invoked when a client advertises a client channel.
  ///
  /// Requires the capability WebSocketServerCapabilities::ClientPublish
  std::function<void(uint32_t client_id, const ClientChannel& channel)> onClientAdvertise;

  /// @brief Callback invoked when a client message is received
  std::function<
    void(uint32_t client_id, uint32_t client_channel_id, const std::byte* data, size_t data_len)>
    onMessageData;

  /// @brief Callback invoked when a client unadvertises a client channel.
  ///
  /// Requires the capability WebSocketServerCapabilities::ClientPublish
  std::function<void(uint32_t client_id, uint32_t client_channel_id)> onClientUnadvertise;

  /// @brief Callback invoked when a client requests parameters.
  ///
  /// Requires the capability WebSocketServerCapabilities::Parameters.
  ///
  /// @param client_id The client ID.
  /// @param request_id A request ID unique to this client. May be NULL.
  /// @param param_names A list of parameter names to fetch. If empty, this
  /// method should return all parameters.
  ///
  /// @deprecated Use ParameterHandler instead. This callback is not invoked
  /// when a ParameterHandler is registered on the server.
  [[deprecated(
    "Use ParameterHandler instead. This callback is not invoked when a ParameterHandler is "
    "registered on the server."
  )]] std::
    function<std::vector<Parameter>(
      uint32_t client_id, std::optional<std::string_view> request_id,
      const std::vector<std::string_view>& param_names
    )> onGetParameters;

  /// @brief Callback invoked when a client sets parameters.
  ///
  /// Requires the capability WebSocketServerCapabilities::Parameters.
  ///
  /// This function should return the updated parameters. All clients subscribed
  /// to updates for the returned parameters will be notified.
  ///
  /// @param client_id The client ID.
  /// @param request_id A request ID unique to this client. May be NULL.
  /// @param param_names A list of updated parameter values.
  ///
  /// @deprecated Use ParameterHandler instead. This callback is not invoked
  /// when a ParameterHandler is registered on the server.
  [[deprecated(
    "Use ParameterHandler instead. This callback is not invoked when a ParameterHandler is "
    "registered on the server."
  )]] std::
    function<std::vector<Parameter>(
      uint32_t client_id, std::optional<std::string_view> request_id,
      const std::vector<ParameterView>& params
    )> onSetParameters;

  /// @brief Callback invoked when a client subscribes to the named parameters
  /// for the first time.
  ///
  /// Requires the capability WebSocketServerCapabilities::Parameters.
  ///
  /// @param param_names A list of parameter names.
  std::function<void(const std::vector<std::string_view>& param_names)> onParametersSubscribe;

  /// @brief Callback invoked when the last client unsubscribes from the named
  /// parameters.
  ///
  /// Requires the capability WebSocketServerCapabilities::Parameters.
  ///
  /// @param param_names A list of parameter names.
  std::function<void(const std::vector<std::string_view>& param_names)> onParametersUnsubscribe;

  /// @brief Callback invoked when a client requests connection graph updates.
  ///
  /// Requires the capability WebSocketServerCapabilities::ConnectionGraph
  ///
  /// @warning Do not call publishConnectionGraph from within this callback; doing so will deadlock.
  std::function<void()> onConnectionGraphSubscribe;

  /// @brief Callback invoked when a client unsubscribes from connection graph updates.
  ///
  /// Requires the capability WebSocketServerCapabilities::ConnectionGraph
  ///
  /// @warning Do not call publishConnectionGraph from within this callback; doing so will deadlock.
  std::function<void()> onConnectionGraphUnsubscribe;

  /// @brief Callback invoked when a client connects to the server.
  std::function<void()> onClientConnect;

  /// @brief Callback invoked when a client disconnects from the server.
  std::function<void()> onClientDisconnect;
  /// @brief Callback invoked when a playback control request is sent from the client.
  ///
  /// Requires the capability WebSocketServerCapabilities::PlaybackControl
  ///
  /// @param playback_control_request The playback control request.
  /// @return The playback state to send back to the client.
  ///
  /// @note Since this playback state is in response to a specific request from the client, the
  /// `request_id` field in the returned `PlaybackState` will be overwritten to match the request_id
  /// in `playback_control_request`.
  std::function<
    std::optional<PlaybackState>(const PlaybackControlRequest& playback_control_request)>
    onPlaybackControlRequest;
};
#if defined(__GNUC__) || defined(__clang__)
#pragma GCC diagnostic pop
#elif defined(_MSC_VER)
#pragma warning(pop)
#endif

/// @brief TLS configuration for a WebSocket server.
struct TlsIdentity {
  /// @brief PEM-encoded X.509 certificate for the server.
  ///
  /// Only the first certificate in the PEM data is used.
  std::vector<std::byte> cert;
  /// @brief PEM-encoded PKCS#8 private key for the server.
  std::vector<std::byte> key;
};

/// @brief Options for a WebSocket server.
struct WebSocketServerOptions {
  friend class WebSocketServer;

  /// @brief The logging context for this server.
  Context context;
  /// @brief The name of the server.
  std::string name;
  /// @brief The host address of the server.
  std::string host = "127.0.0.1";
  /// @brief The port of the server. Default is 8765, which matches the Foxglove app.
  uint16_t port = 8765;
  /// @brief The callbacks of the server.
  WebSocketServerCallbacks callbacks;
  /// @brief The capabilities of the server.
  WebSocketServerCapabilities capabilities = WebSocketServerCapabilities::None;
  /// @brief The supported encodings of the server.
  std::vector<std::string> supported_encodings;
  /// @brief An optional session ID for the server.
  ///
  /// This allows the client to understand if the connection is a re-connection or if it is
  /// connecting to a new server instance. This can for example be a timestamp or a UUID.
  ///
  /// By default, the server will generate a session ID based on the current time.
  std::optional<std::string> session_id = std::nullopt;
  /// @brief A fetch asset handler callback.
  FetchAssetHandler fetch_asset;
  /// @brief A sink channel filter callback.
  SinkChannelFilterFn sink_channel_filter;
  /// @brief A parameter handler.
  ///
  /// When set, this handler takes precedence over the deprecated
  /// `onGetParameters` / `onSetParameters` callbacks. Registering a handler
  /// also automatically advertises the `Parameters` capability. Subscribe /
  /// unsubscribe notifications still go through the `onParametersSubscribe` /
  /// `onParametersUnsubscribe` callbacks on `WebSocketServerCallbacks`; wire
  /// those up separately if you want to be notified.
  ///
  /// Both `ParameterHandler::onGet` and `ParameterHandler::onSet` are
  /// required when a handler is supplied; setting only one returns
  /// `FoxgloveError::ValueError` from `WebSocketServer::create`.
  ParameterHandler parameter_handler;
  /// @brief TLS configuration for the server.
  ///
  /// When set, the server only accepts `wss://` connections. If the
  /// certificate or key cannot be parsed, `WebSocketServer::create` returns an
  /// error.
  std::optional<TlsIdentity> tls_identity = std::nullopt;
  /// @cond foxglove_internal
  /// @brief (internal) Information about the server, which is shared with clients.
  ///
  /// This option is for internal use only and may change.
  std::optional<std::map<std::string, std::string>> server_info = std::nullopt;
  /// @endcond

  /// @brief The time range for playback. This applies if the server is playing back a fixed time
  /// range of data.
  ///
  /// @note Setting this option implies the PlaybackControl capability
  std::optional<std::pair<uint64_t, uint64_t>> playback_time_range = std::nullopt;
  /// @brief Override the message backlog size.
  ///
  /// The server buffers outgoing log entries into a queue per connected client. If the backlog size
  /// is exceeded, the oldest entries are dropped. Control-plane messages use a separate queue of
  /// the same size; if that queue fills, the slow client is disconnected.
  ///
  /// By default, the server buffers 1024 messages per client.
  std::optional<size_t> message_backlog_size = std::nullopt;
  // New fields are appended last so that adding them preserves the layout of pre-existing fields.
};

/// @brief A WebSocket server for visualization in Foxglove.
///
/// After your server is started, you can open the Foxglove app to visualize your data. See
/// [Connecting to data].
///
/// [Connecting to data]: https://docs.foxglove.dev/docs/connecting-to-data/introduction
///
/// @note WebSocketServer is fully thread-safe, but WebSocketServerCallbacks may be invoked
/// concurrently from multiple threads, so you will need to use synchronization in your callbacks.
class WebSocketServer final {
public:
  /// @brief Create a new WebSocket server with the given options.
  static FoxgloveResult<WebSocketServer> create(WebSocketServerOptions&& options);

  /// Get the port on which the server is listening.
  [[nodiscard]] uint16_t port() const;

  /// @brief Get the current number of connected clients.
  [[nodiscard]] size_t clientCount() const;

  /// @brief Gracefully shut down the WebSocket server.
  FoxgloveError stop();

  /// @brief Publishes the current server timestamp to all clients.
  ///
  /// Requires the capability WebSocketServerCapabilities::Time.
  ///
  /// @param timestamp_nanos An epoch offset in nanoseconds.
  void broadcastTime(uint64_t timestamp_nanos) const noexcept;

  /// @brief Publishes the current playback state to all clients.
  ///
  /// Requires the capability WebSocketServerCapabilities::PlaybackControl.
  ///
  /// @param playback_state The playback state to publish.
  void broadcastPlaybackState(const PlaybackState& playback_state) const noexcept;

  /// @brief Sets a new session ID and notifies all clients, causing them to
  /// reset their state.
  ///
  /// If `session_id` is not provided, generates a new one based on the current
  /// timestamp.
  ///
  /// @param session_id Optional session ID.
  [[nodiscard]] FoxgloveError clearSession(
    std::optional<std::string_view> session_id = std::nullopt
  ) const noexcept;

  /// @brief Advertises support for the provided service.
  ///
  /// This service will be available for clients to use until it is removed with
  /// `removeService()`, or the server is stopped.
  ///
  /// This method will fail for various reasons, with the following error codes:
  ///
  /// - `DuplicateService`: A service with the same name is already registered.
  /// - `MissingRequestEncoding`: The service didn't declare a request
  ///   encoding, and the server was not configured with a global list of
  ///   supported encodings.
  /// - `ServicesNotSupported`: The server was not configured with the
  ///   `Services` capability.
  ///
  /// @param service The service to add.
  [[nodiscard]] FoxgloveError addService(Service&& service) const noexcept;

  /// @brief Removes a service that was previously advertised.
  ///
  /// This method will fail with `FoxgloveError::Utf8Error` if the service name
  /// is not a valid UTF-8 string.
  ///
  /// @param name The name of the service to remove.
  [[nodiscard]] FoxgloveError removeService(std::string_view name) const noexcept;

  /// @brief Publishes parameter values to all subscribed clients.
  ///
  /// Requires the capability WebSocketServerCapabilities::Parameters.
  ///
  /// @param params Updated parameters.
  void publishParameterValues(std::vector<Parameter>&& params);

  /// @brief Publish a connection graph to all subscribed clients.
  ///
  /// @param graph The connection graph to publish.
  ///
  /// This requires the capability WebSocketServerCapabilities::ConnectionGraph
  void publishConnectionGraph(ConnectionGraph& graph);

  /// @brief Publishes a status message to all clients.
  ///
  /// The server may send this message at any time. Client developers may use it
  /// for debugging purposes, display it to the end user, or ignore it.
  ///
  /// The caller may optionally provide a message ID, which can be used in a
  /// subsequent call to `removeStatus()`.
  ///
  /// @param level Status level value.
  /// @param message Status message.
  /// @param id Optional message ID.
  [[nodiscard]] FoxgloveError publishStatus(
    WebSocketServerStatusLevel level, std::string_view message,
    std::optional<std::string_view> id = std::nullopt
  ) const noexcept;

  /// @brief Sends a status message to a single client.
  ///
  /// The client is identified by the `client_id` passed to WebSocketServerCallbacks. If the
  /// client is unknown or has disconnected, the status is silently dropped and this method returns
  /// FoxgloveError::Ok. This is not an error, because a client can disconnect at any time.
  ///
  /// This method may be called from within WebSocketServerCallbacks, such as
  /// `onClientAdvertise`.
  ///
  /// The caller may optionally provide a message ID, which can be used in a
  /// subsequent call to `removeStatus()`.
  ///
  /// @param client_id Client ID.
  /// @param level Status level value.
  /// @param message Status message.
  /// @param id Optional message ID.
  [[nodiscard]] FoxgloveError sendStatus(
    uint32_t client_id, WebSocketServerStatusLevel level, std::string_view message,
    std::optional<std::string_view> id = std::nullopt
  ) const noexcept;

  /// @brief Removes status messages from all clients.
  ///
  /// Previously published status messages are referenced by ID.
  ///
  /// @param ids Message IDs.
  [[nodiscard]] FoxgloveError removeStatus(const std::vector<std::string_view>& ids) const;

private:
  WebSocketServer(
    foxglove_websocket_server* server, std::unique_ptr<WebSocketServerCallbacks> callbacks,
    std::unique_ptr<FetchAssetHandler> fetch_asset,
    std::unique_ptr<SinkChannelFilterFn> sink_channel_filter,
    std::unique_ptr<ParameterHandler> parameter_handler
  );

  std::unique_ptr<WebSocketServerCallbacks> callbacks_;
  std::unique_ptr<FetchAssetHandler> fetch_asset_;
  std::unique_ptr<SinkChannelFilterFn> sink_channel_filter_;
  std::unique_ptr<ParameterHandler> parameter_handler_;
  std::unique_ptr<foxglove_websocket_server, foxglove_error (*)(foxglove_websocket_server*)> impl_;
};

}  // namespace foxglove
