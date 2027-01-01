#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <queue>
#include <regex>
#include <thread>
#include <unordered_set>
#include <variant>

#include <rclcpp/rclcpp.hpp>
#include <rmw/types.h>
#include <rosgraph_msgs/msg/clock.hpp>
#include <rosx_introspection/ros_parser.hpp>
#include <std_msgs/msg/u_int32.hpp>

#include <foxglove/fetch_asset.hpp>
#include <foxglove/foxglove.hpp>
#include <foxglove/parameter_handler.hpp>
#include <foxglove/system_info.hpp>
#include <foxglove/websocket.hpp>
#ifdef FOXGLOVE_REMOTE_ACCESS
#include <foxglove/remote_access.hpp>
#endif
#include <foxglove_bridge/generic_client.hpp>
#include <foxglove_bridge/message_definition_cache.hpp>
#include <foxglove_bridge/param_utils.hpp>
#include <foxglove_bridge/parameter_interface.hpp>
#include <foxglove_bridge/utils.hpp>

namespace foxglove_bridge {

extern const char FOXGLOVE_BRIDGE_VERSION[];
extern const char FOXGLOVE_BRIDGE_GIT_HASH[];

using Subscription = rclcpp::GenericSubscription::SharedPtr;
using Publication = rclcpp::GenericPublisher::SharedPtr;

using MapOfSets = std::unordered_map<std::string, std::unordered_set<std::string>>;
using ServicesByType = std::unordered_map<std::string, std::string>;

using ClientId = uint32_t;
using SinkId = uint64_t;
using ChannelId = uint64_t;
using ChannelAndClientId = std::pair<ChannelId, ClientId>;
struct ClientAdvertisement {
  Publication publisher;
  std::string topicName;
  std::string topicType;
  std::string encoding;
  std::shared_ptr<RosMsgParser::Parser> jsonParser;
};

class ClientChannelError : public std::runtime_error {
public:
  ClientChannelError(const std::string& msg)
      : std::runtime_error(msg) {}
};

class FoxgloveBridge : public rclcpp::Node {
public:
  using TopicAndDatatype = std::pair<std::string, std::string>;

  FoxgloveBridge(const rclcpp::NodeOptions& options = rclcpp::NodeOptions());

  ~FoxgloveBridge();

  void rosgraphPollThread();

  void updateAdvertisedTopics(
    const std::map<std::string, std::vector<std::string>>& topicNamesAndTypes);

  void updateAdvertisedServices();

  void updateConnectionGraph(
    const std::map<std::string, std::vector<std::string>>& topicNamesAndTypes);

  /// Returns the current connection graph subscriber refcount. Exposed for testing.
  int graphSubscriptionCount() const noexcept {
    return _graphSubscriptionCount.load();
  }

private:
  struct PairHash {
    template <class T1, class T2>
    std::size_t operator()(const std::pair<T1, T2>& pair) const {
      return std::hash<T1>()(pair.first) ^ std::hash<T2>()(pair.second);
    }
  };

  std::unique_ptr<foxglove::WebSocketServer> _server;
  std::unique_ptr<foxglove::SystemInfoPublisher> _sysinfoPublisher;
  std::unordered_map<ChannelId, foxglove::RawChannel> _channels;
  // Channels on the server context that do not proxy a ROS topic (for example, the SDK's system
  // info channel). Their data is sourced elsewhere, so client subscriptions to them need no ROS
  // subscription. Guarded by _subscriptionsMutex.
  std::unordered_set<ChannelId> _nonRosChannelIds;

  // One shared ROS subscription per channel, reference-counted by client subscriptions
  struct CachedMessage {
    std::vector<uint8_t> data;
    uint64_t timestamp;
  };
  using Gid = std::array<uint8_t, RMW_GID_STORAGE_SIZE>;
  struct PublisherCache {
    std::deque<CachedMessage> messages;
    size_t maxMessages = 1;
  };
  struct ChannelSubscription {
    Subscription rosSubscription;
    std::unordered_set<ClientId> wsClientIds;
    std::unordered_set<ClientId> gatewayClientIds;
    std::string datatype;
    rclcpp::QoS qos{10};
    // The QoS was determined while the topic had no publishers, so it is re-evaluated once the
    // first publisher is discovered.
    bool qosDeterminedWithoutPublishers = false;
    // Per-publisher message cache for transient_local topics, replayed to late subscribers.
    std::map<Gid, PublisherCache> publisherCaches;
  };
  std::unordered_map<ChannelId, ChannelSubscription> _subscriptions;

  using ClientChannelSet = std::unordered_set<ChannelAndClientId, PairHash>;

  std::unordered_map<ChannelAndClientId, ClientAdvertisement, PairHash> _clientAdvertisedTopics;
  // Client channels rejected by client_topic_whitelist; their messages are dropped silently.
  // Unadvertising one removes the error status its client was sent.
  ClientChannelSet _rejectedClientChannels;
  foxglove::WebSocketServerCapabilities _capabilities;

#ifdef FOXGLOVE_REMOTE_ACCESS
  std::unique_ptr<foxglove::RemoteAccessGateway> _gateway;
  std::unordered_map<ChannelAndClientId, ClientAdvertisement, PairHash>
    _gatewayClientAdvertisedTopics;
  ClientChannelSet _gatewayRejectedClientChannels;
#endif
  ServicesByType _advertisedServices;
  std::unordered_map<std::string, GenericClient::SharedPtr> _serviceClients;
  std::unordered_map<std::string, std::unique_ptr<foxglove::ServiceHandler>> _serviceHandlers;

  foxglove_bridge::MessageDefinitionCache _messageDefinitionCache;
  std::vector<std::regex> _topicWhitelistPatterns;
  std::vector<std::regex> _serviceWhitelistPatterns;
  std::vector<std::regex> _clientTopicWhitelistPatterns;
  std::vector<std::regex> _assetUriAllowlistPatterns;
  std::vector<std::regex> _bestEffortQosTopicWhiteListPatterns;
#ifdef FOXGLOVE_REMOTE_ACCESS
  std::vector<std::regex> _videoTranscodeTopicDenyPatterns;
  std::vector<std::regex> _pointCloudCompressionTopicDenyPatterns;
  uint8_t _pointCloudCompressionQuantizationBits =
    DEFAULT_POINT_CLOUD_COMPRESSION_QUANTIZATION_BITS;
  foxglove::DracoMethod _pointCloudCompressionMethod = foxglove::DracoMethod::KdTree;
#endif
  std::shared_ptr<ParameterInterface> _paramInterface;
  rclcpp::CallbackGroup::SharedPtr _subscriptionCallbackGroup;
  rclcpp::CallbackGroup::SharedPtr _clientPublishCallbackGroup;
  rclcpp::CallbackGroup::SharedPtr _servicesCallbackGroup;
  std::mutex _subscriptionsMutex;
  std::mutex _clientAdvertisementsMutex;
  std::mutex _servicesMutex;
  std::unique_ptr<std::thread> _rosgraphPollThread;
  size_t _minQosDepth = DEFAULT_MIN_QOS_DEPTH;
  size_t _maxQosDepth = DEFAULT_MAX_QOS_DEPTH;
  std::shared_ptr<rclcpp::Subscription<rosgraph_msgs::msg::Clock>> _clockSubscription;
  bool _useSimTime = false;
  std::atomic<int> _graphSubscriptionCount = 0;
  bool _includeHidden = false;
  bool _disableLoanMessage = true;
  std::unordered_map<std::string, std::shared_ptr<RosMsgParser::Parser>> _jsonParsers;
  std::atomic<bool> _shuttingDown = false;
  foxglove::Context _serverContext;

  rclcpp::Publisher<std_msgs::msg::UInt32>::SharedPtr _clientCountPublisher;

  void subscribeConnectionGraph(bool subscribe);

  void subscribe(ChannelId channelId, const foxglove::ClientMetadata& client);

  void unsubscribe(ChannelId channelId, const foxglove::ClientMetadata& client);

  void clientAdvertise(ClientId clientId, const foxglove::ClientChannel& channel);

  void clientUnadvertise(ClientId clientId, ChannelId clientChannelId);

  void clientMessage(ClientId clientId, ChannelId clientChannelId, const std::byte* data,
                     size_t dataLen);

  // Each parameter op carries enough state to be handled by the worker thread.
  // Get and Set ops own their responders; Subscribe/Unsubscribe carry just the
  // parameter names so they serialize with get/set on the same queue.
  struct GetParamsOp {
    std::vector<std::string> names;
    foxglove::GetParametersResponder responder;
  };
  struct SetParamsOp {
    std::vector<foxglove::Parameter> parameters;
    foxglove::SetParametersResponder responder;
  };
  struct SubscribeParamsOp {
    std::vector<std::string> names;
  };
  struct UnsubscribeParamsOp {
    std::vector<std::string> names;
  };
  using ParameterOp =
    std::variant<GetParamsOp, SetParamsOp, SubscribeParamsOp, UnsubscribeParamsOp>;

  // Wire the parameter-related callbacks/handler on a server or gateway options struct.
  // Both options structs share these field types; this helper keeps the WS and gateway
  // sites in sync.
  void wireParameterCallbacks(
    std::function<void(const std::vector<std::string_view>&)>& onSubscribe,
    std::function<void(const std::vector<std::string_view>&)>& onUnsubscribe,
    foxglove::ParameterHandler& handler);

  void enqueueParameterOp(ParameterOp&& op);
  void parameterWorkerLoop();
  void handleGetParams(GetParamsOp&& op);
  void handleSetParams(SetParamsOp&& op);
  void handleSubscribeParams(SubscribeParamsOp&& op);
  void handleUnsubscribeParams(UnsubscribeParamsOp&& op);

  void parameterUpdates(const std::vector<foxglove::Parameter>& parameters);

  std::mutex _paramOpMutex;
  std::condition_variable _paramOpCv;
  std::queue<ParameterOp> _paramOpQueue;
  bool _paramOpShutdown = false;
  std::unique_ptr<std::thread> _paramWorkerThread;

  // Parameter subscription refcount, owned by the worker thread.
  //
  // The websocket server and remote access gateway each independently maintain
  // state about parameter subscriptions on behalf of clients. They each fire
  // onParametersSubscribe when the first subscriber subscribes to a particular
  // parameter, and onParametersUnsubscribe when the last subscriber
  // unsubscribes. We use this map to aggregate subscriptions across the two
  // transports.
  std::unordered_map<std::string, int> _paramSubscriberCount;

  void rosMessageHandler(ChannelId channelId, std::shared_ptr<const rclcpp::SerializedMessage> msg,
                         const rclcpp::MessageInfo& messageInfo);

  Subscription createRosSubscription(ChannelId channelId, const std::string& topic,
                                     const std::string& datatype, const rclcpp::QoS& qos);

  void createOrIncrementSubscription(ChannelId channelId, ClientId clientId, bool isGateway,
                                     std::optional<SinkId> sinkId = std::nullopt);
  void createOrIncrementSubscriptionLocked(ChannelId channelId, ClientId clientId, bool isGateway,
                                           std::optional<SinkId> sinkId = std::nullopt);

  void removeOrDecrementSubscription(ChannelId channelId, ClientId clientId, bool isGateway);
  void removeOrDecrementSubscriptionLocked(ChannelId channelId, ClientId clientId, bool isGateway);

  enum class ClientTransport {
    WebSocket,
#ifdef FOXGLOVE_REMOTE_ACCESS
    Gateway,
#endif
  };

  // Shared helpers for client publish (used by both WebSocket and gateway paths).
  // Must be called with _clientAdvertisementsMutex held. May throw.

  // Returns whether client_topic_whitelist allows a client to publish on the resolved
  // `topicName`. Otherwise rejects the client channel: logs a warning, sends the client an error
  // status (removed again on unadvertise), and records the channel so that the message handlers
  // drop its messages silently.
  bool admitClientChannel(ClientTransport transport, ClientId clientId, ChannelId channelId,
                          const std::string& topicName);
  ClientAdvertisement createClientPublisher(const std::string& topicName,
                                            const std::string& topicType,
                                            const std::string& encoding,
                                            const std::byte* schemaData, size_t schemaLen);
  void publishClientData(const ClientAdvertisement& ad, const std::byte* data, size_t dataLen);

  void handleServiceRequest(const foxglove::ServiceRequest& request,
                            foxglove::ServiceResponder&& responder);

  void fetchAsset(const std::string_view uri, foxglove::FetchAssetResponder&& responder);

  void onClientConnect();

  void onClientDisconnect();

  void publishClientCount();

  struct TopicQosInfo {
    size_t publisherCount = 0;
    size_t reliableCount = 0;
    size_t transientLocalCount = 0;
    size_t totalHistoryDepth = 0;
    bool bestEffortForced = false;
  };

  TopicQosInfo collectTopicQosInfo(const std::string& topic);

  rclcpp::QoS determineQoS(const std::string& topic);

  void initPublisherCaches(ChannelSubscription& channelSub, const std::string& topic);

  void updateSubscriptionQos();

#ifdef FOXGLOVE_REMOTE_ACCESS
  void gatewaySubscribe(uint32_t clientId, const foxglove::ChannelDescriptor& channel);
  void gatewayUnsubscribe(uint32_t clientId, const foxglove::ChannelDescriptor& channel);
  void gatewayClientAdvertise(uint32_t clientId, const foxglove::ChannelDescriptor& channel);
  void gatewayClientUnadvertise(uint32_t clientId, const foxglove::ChannelDescriptor& channel);
  void gatewayClientMessage(uint32_t clientId, const foxglove::ChannelDescriptor& channel,
                            const std::byte* data, size_t dataLen);
  void gatewayConnectionStatusChanged(foxglove::RemoteAccessConnectionStatus status);
  foxglove::QosProfile classifyRemoteAccessQos(const foxglove::ChannelDescriptor& channel);
  bool shouldSuppressRemoteAccessVideoTranscode(const foxglove::ChannelDescriptor& channel);
  foxglove::PointCloudCompression selectRemoteAccessPointCloudCompression(
    const foxglove::ChannelDescriptor& channel);
#endif
};

}  // namespace foxglove_bridge
