use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use indexmap::IndexSet;
use libwebrtc::video_source::{RtcVideoSource, native::NativeVideoSource};
use livekit::options::{TrackPublishOptions, VideoCodec, VideoEncoderBackend};
use livekit::rtc_engine::lk_runtime::LkRuntime;
use livekit::{
    ByteStreamReader, Room, StreamByteOptions,
    data_stream::api::StreamError,
    id::{ParticipantIdentity, ParticipantSid},
};
use livekit::{StreamWriter, prelude::*};
use parking_lot::RwLock;
use smallvec::SmallVec;
use tokio::io::AsyncReadExt;
use tokio::runtime::Handle;
use tokio_util::{io::StreamReader, sync::CancellationToken};
use tracing::{debug, error, info, trace, warn};

use crate::protocol::v2::DecodeError;
use crate::protocol::v2::parameter::Parameter;
use crate::protocol::v2::server::ParameterValues;
use crate::remote_access::point_cloud_compression::{
    PointCloudCompressionPolicy, resolve_point_cloud_compression,
};
use crate::remote_common::connection_graph::ConnectionGraph;
use crate::remote_common::{
    AnyClient, ClientId,
    fetch_asset::AssetResponder,
    parameters::{GetParametersResponder, ParameterHandler, SetParametersResponder},
    service::{CallId, Service, ServiceId, ServiceMap},
};
use crate::time::millis_since_epoch;
use crate::{
    ChannelDescriptor, ChannelId, Context, FoxgloveError, Metadata, RawChannel, Schema, Sink,
    SinkChannelFilter, SinkId,
    protocol::v2::{
        BinaryMessage, JsonMessage,
        client::{self, ClientMessage},
        server::{
            AdvertiseServices, MessageData, Pong, RemoveStatus, ServerInfo, ServiceCallFailure,
            Status, Unadvertise, UnadvertiseServices, advertise,
            advertise_schema_table::SchemaTable, advertise_services,
        },
    },
    remote_access::qos::{QosClassifier, Reliability},
    remote_access::suppress_video_transcode::SuppressVideoTranscode,
    remote_access::{
        AssetHandler, Capability, Listener, RemoteAccessError,
        channel_registry::ChannelRegistry,
        client::Client,
        parameter_subscriptions::ParameterSubscriptions,
        participant::{Participant, ParticipantRegistry, ParticipantWriter},
        protocol_version,
        rtt_tracker::RttTracker,
        track_slots::TrackSlots,
    },
};

mod data_track;
pub(super) use data_track::{DataTrack, OversizedDropReport};
mod point_cloud_track;
pub(super) use point_cloud_track::PointCloudPublisher;
mod video_track;
pub(super) use video_track::{
    VideoInputSchema, VideoMetadata, VideoPublisher, resolve_video_input_schema,
};

/// Whether a byte stream read error means the sender simply went away.
///
/// `UnexpectedEof` is a stream that ended mid-frame. `AbnormalEnd` is LiveKit
/// aborting the reader because the sending participant disconnected, which is
/// the routine outcome when a viewer closes its tab.
fn is_expected_stream_end(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        return true;
    }
    matches!(
        e.get_ref().and_then(|e| e.downcast_ref::<StreamError>()),
        Some(StreamError::AbnormalEnd(_))
    )
}

#[derive(Debug)]
struct SessionStats {
    participants: usize,
    subscriptions: usize,
    video_tracks: usize,
}

const CONTROL_CHANNEL_TOPIC: &str = "control";
const MESSAGE_FRAME_SIZE: usize = 5; // 1 byte opcode + u32 LE length
const MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024; // 16 MiB

pub(super) const DEFAULT_MESSAGE_BACKLOG_SIZE: usize = 1024;

/// Idle period before clearing a channel's oversized-drop warning.
///
/// This is longer than the report throttle window, so a channel under
/// continuous drops does not flap between warning and cleared states.
const DROP_STATUS_QUIET_PERIOD: Duration =
    Duration::from_secs(2 * data_track::OVERSIZED_WARN_INTERVAL.as_secs());

/// How often the warning sweeper checks for expired channel warnings.
const WARNING_SWEEP_INTERVAL: Duration = Duration::from_secs(15);

/// Interval between throttled point-cloud compression warnings for one channel.
const COMPRESSION_WARN_INTERVAL: Duration = Duration::from_secs(30);

/// Idle period before clearing a channel's compression warning. Longer than the report
/// interval so a continuously-failing channel does not flap between warning and cleared.
const COMPRESSION_WARN_QUIET_PERIOD: Duration =
    Duration::from_secs(2 * COMPRESSION_WARN_INTERVAL.as_secs());

/// Default per-message size limit for lossy data-track channels, in bytes.
/// Messages larger than this are dropped before publish so one oversized channel
/// cannot monopolize the shared data channel and starve the others (see FLE-592).
pub(super) const DEFAULT_MAX_DATA_TRACK_MESSAGE_SIZE: usize = 100 * 1024;

/// Minimum configurable data-track message limit, in bytes. A message of ~1200
/// bytes fits in a single WebRTC data-channel packet — LiveKit's recommended
/// maximum frame size, above which a frame is segmented and, since delivery is
/// unreliable, lost whole if any segment is lost. A smaller limit only sheds
/// more aggressively without improving reliability.
pub(super) const MIN_DATA_TRACK_MESSAGE_SIZE: usize = 1200;

// The default must satisfy the configurable minimum.
const _: () = assert!(DEFAULT_MAX_DATA_TRACK_MESSAGE_SIZE >= MIN_DATA_TRACK_MESSAGE_SIZE);

/// Maximum number of data tracks a session publishes at once. LiveKit Cloud rejects data
/// track publishes beyond 200 per participant.
pub(super) const DEFAULT_MAX_DATA_TRACKS: usize = 200;

/// The default codec for published video tracks.
///
/// We prefer H.264 so that the libwebrtc nvenc encoder (H.264-only) can be used on Linux
/// hosts that have nvenc available. VP8/VP9/AV1 paths are software-only in our builds, so
/// H.264 is at worst parity elsewhere.
///
/// Exception: on macOS we publish VP8 instead. On the macOS VideoToolbox H.264 path we
/// observed (FLE-579) that the default negotiated H.264 level (Constrained Baseline 3.1)
/// limits the stream to 720p, and that encoded output paused for several seconds at a
/// time while the encoder adapted to bitrate changes; VP8 reached full 1080p without
/// those pauses. The H.264 level default is not macOS-specific and is tracked separately
/// in FLE-584. We also evaluated H.265 on macOS (FLE-587): it reaches full 1080p with a
/// VideoToolbox hardware encode path, but browser decode support is not broad enough to
/// make it the default; it remains reachable via the `FOXGLOVE_VIDEO_CODEC` override.
const DEFAULT_VIDEO_CODEC: VideoCodec = if cfg!(target_os = "macos") {
    VideoCodec::VP8
} else {
    VideoCodec::H264
};

/// Whether `backend` cannot encode `codec` on this host, in which case libwebrtc falls back to
/// another encoder.
fn encoder_backend_unavailable(backend: VideoEncoderBackend, codec: VideoCodec) -> bool {
    backend != VideoEncoderBackend::Auto
        && !LkRuntime::instance()
            .pc_factory()
            .video_encoder_codecs(backend)
            .contains(&codec.into())
}

/// Warns once per process if `backend` cannot encode `codec` on this host.
fn warn_if_encoder_backend_unavailable(backend: VideoEncoderBackend, codec: VideoCodec) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    if !WARNED.is_completed() && encoder_backend_unavailable(backend, codec) {
        WARNED.call_once(|| {
            warn!(
                "video encoder backend {backend:?} cannot encode {codec:?} on this host, \
                 falling back to another encoder"
            );
        });
    }
}

/// The operation code for the message framing for protocol v2.
/// Distinguishes between frames containing JSON messages vs binary messages.
#[derive(Clone, Copy, Debug)]
#[repr(u8)]
enum OpCode {
    /// The frame contains a JSON message.
    Text = 1,
    /// The frame contains a binary message.
    Binary = 2,
}

/// Encodes a JSON message with the v2 byte stream framing (1 byte opcode + 4 byte LE length + payload).
pub(super) fn encode_json_message(message: &impl JsonMessage) -> Bytes {
    let payload = message.to_string();
    let payload = payload.as_bytes();
    let mut buf = Vec::with_capacity(MESSAGE_FRAME_SIZE + payload.len());
    buf.push(OpCode::Text as u8);
    let len = u32::try_from(payload.len()).expect("message too large");
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(payload);
    Bytes::from(buf)
}

pub(super) fn encode_binary_message<'a>(message: &impl BinaryMessage<'a>) -> Bytes {
    let msg_len = message.encoded_len();
    let mut buf = Vec::with_capacity(MESSAGE_FRAME_SIZE + msg_len);
    buf.push(OpCode::Binary as u8);
    buf.extend_from_slice(
        &u32::try_from(msg_len)
            .expect("message too large")
            .to_le_bytes(),
    );
    message.encode(&mut buf);
    Bytes::from(buf)
}

/// Stable per-channel id for the oversized-drop warning.
fn drop_status_id(channel_id: ChannelId) -> String {
    format!("channel-drops-{}", u64::from(channel_id))
}

/// Stable per-channel id for the point-cloud compression warning, so repeats replace the
/// previous status instead of stacking, and recovery/unadvertise can clear it.
fn compression_status_id(channel_id: ChannelId) -> String {
    format!("point-cloud-compression-{}", u64::from(channel_id))
}

/// Formats a byte count with binary units and trimmed decimal zeros.
fn format_byte_size(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let bytes_f = bytes as f64;
    if bytes_f >= MIB {
        format!("{} MiB", trim_trailing_zeros(bytes_f / MIB))
    } else if bytes_f >= KIB {
        format!("{} KiB", trim_trailing_zeros(bytes_f / KIB))
    } else {
        format!("{bytes} bytes")
    }
}

/// Renders `value` with up to two decimal places, dropping any trailing zeros
/// and a bare trailing decimal point (`100.00` → `100`, `1.50` → `1.5`).
fn trim_trailing_zeros(value: f64) -> String {
    let formatted = format!("{value:.2}");
    formatted
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

/// Status ID for the warning on a channel waiting for a data track slot.
fn data_track_limit_status_id(channel_id: ChannelId) -> String {
    format!("data-track-limit-{}", u64::from(channel_id))
}

/// Builds the viewer-facing warning for a channel waiting for a data track slot.
fn build_data_track_limit_status(channel_id: ChannelId, topic: &str, max: usize) -> Status {
    Status::warning(format!(
        "Not streaming topic {topic}: the device is already streaming the maximum of \
         {max} lossy topics. It will start when another topic is unsubscribed."
    ))
    .with_id(data_track_limit_status_id(channel_id))
}

/// Builds the viewer-facing warning for a throttled oversized data-track drop.
fn build_drop_status(channel_id: ChannelId, topic: &str, report: OversizedDropReport) -> Status {
    let messages = if report.dropped_since_last == 1 {
        "message"
    } else {
        "messages"
    };
    Status::warning(format!(
        "Dropped {} {messages} on topic {topic}: exceeds {} per-message size limit",
        report.dropped_since_last,
        format_byte_size(report.size_limit),
    ))
    .with_id(drop_status_id(channel_id))
}

/// Latest oversized-drop warning state for a channel.
#[derive(Debug, Clone, Copy)]
struct ActiveDropStatus {
    last_report: std::time::Instant,
    report: OversizedDropReport,
}

/// Latest point-cloud compression warning state for a channel.
///
/// Owned by the session (not the transcoding publisher), keyed per channel, so it
/// outlives the publisher tasks that come and go with the subscriber count. `message` is
/// the last warning text, retained to replay to a late subscriber.
struct ActiveCompressionWarning {
    last_report: std::time::Instant,
    message: String,
}

/// Drains and returns the channels whose most recent report is at least `quiet_period`
/// old, leaving fresher entries in place. `last_report` reads the timestamp from each
/// entry, so this serves both the drop and compression warning maps.
fn drain_expired_warnings<V>(
    statuses: &mut HashMap<ChannelId, V>,
    now: std::time::Instant,
    quiet_period: Duration,
    last_report: impl Fn(&V) -> std::time::Instant,
) -> Vec<ChannelId> {
    let mut expired = Vec::new();
    statuses.retain(|channel_id, status| {
        if now.duration_since(last_report(status)) >= quiet_period {
            expired.push(*channel_id);
            false
        } else {
            true
        }
    });
    expired
}

fn build_advertise_services_msg(services: &[Arc<Service>]) -> Option<AdvertiseServices<'_>> {
    if services.is_empty() {
        return None;
    }
    let msg = AdvertiseServices::new(services.iter().filter_map(|s| {
        advertise_services::Service::try_from(s.as_ref())
            .inspect_err(|err| {
                error!(
                    "Failed to encode service advertisement for {}: {err}",
                    s.name()
                )
            })
            .ok()
    }));
    if msg.services.is_empty() {
        return None;
    }
    Some(msg)
}

/// RemoteAccessSession tracks a connected LiveKit session (the Room)
/// and any state that is specific to that session.
/// We discard this state if we close or lose the connection.
/// [`super::connection::RemoteAccessConnection`] manages the current connected session (if any)
///
/// The Sink impl is at the RemoteAccessSession level (not per-participant)
/// so that it can deliver messages via multi-cast to multiple participants.
pub(super) struct RemoteAccessSession {
    /// A weak reference to the Arc holding the session, handed to background tasks (e.g.
    /// point-cloud publishers) that deliver messages back through the session.
    weak_self: Weak<Self>,
    sink_id: SinkId,
    room: Arc<Room>,
    context: Weak<Context>,
    remote_access_session_id: Option<String>,
    /// Channel-keyed session state: channels, subscriptions, video publishers,
    /// and inverse-indexed client-advertised channels. Participant membership
    /// lives on [`participant_registry`]; parameter subscriptions live on
    /// [`parameter_subscriptions`].
    channel_registry: RwLock<ChannelRegistry>,
    /// Parameter-name → subscriber bookkeeping. Independent lifecycle from
    /// channel subscriptions, so it lives in its own struct.
    parameter_subscriptions: RwLock<ParameterSubscriptions>,
    channel_filter: Option<Arc<dyn SinkChannelFilter>>,
    qos_classifier: Option<Arc<dyn QosClassifier>>,
    suppress_video_transcode: Option<Arc<dyn SuppressVideoTranscode>>,
    listener: Option<Arc<dyn Listener>>,
    capabilities: Vec<Capability>,
    fetch_asset_handler: Option<Arc<dyn AssetHandler>>,
    parameter_handler: Option<Arc<dyn ParameterHandler>>,
    runtime: Handle,
    cancellation_token: CancellationToken,
    services: Arc<parking_lot::RwLock<ServiceMap>>,
    supported_encodings: IndexSet<String>,
    /// Serializes all participant-scoped state mutations: subscription changes, video track
    /// lifecycle operations, client channel advertise/unadvertise, and participant removal.
    /// This prevents TOCTOU races between byte-stream message handlers and room-event handlers,
    /// which run on separate tokio tasks.
    subscription_lock: parking_lot::Mutex<()>,
    /// Signaled by video publishers when video metadata changes, prompting
    /// the sender loop to re-advertise affected channels.
    video_metadata_tx: tokio::sync::watch::Sender<()>,
    video_metadata_rx: tokio::sync::watch::Receiver<()>,
    rtt_tracker: parking_lot::Mutex<RttTracker>,
    ice_rtt_tracker: parking_lot::Mutex<RttTracker>,
    connection_graph: Arc<parking_lot::Mutex<ConnectionGraph>>,
    /// Immutable `ServerInfo` message sent to each participant on connect and reset.
    server_info: ServerInfo,
    /// Participant membership and flush-task lifecycle.
    participant_registry: ParticipantRegistry,
    /// If set, how long the session may remain with zero active participants before returning
    /// to the dormant watch phase. Advertised by the API via the `hello` event's
    /// `deviceWaitForViewerMs` field.
    device_wait_for_viewer: Option<Duration>,
    /// If set (via the `FOXGLOVE_VIDEO_CODEC` environment variable), overrides the per-OS
    /// default codec for published video tracks.
    video_codec_override: Option<VideoCodec>,
    /// Per-message size limit for lossy data-track channels; larger messages are dropped.
    max_data_track_message_size: usize,
    /// Slots for published data tracks. Accessed while holding `subscription_lock`.
    data_track_slots: parking_lot::Mutex<TrackSlots>,
    /// Active oversized-drop warnings, keyed by channel.
    active_drop_statuses: parking_lot::Mutex<HashMap<ChannelId, ActiveDropStatus>>,
    /// Active point-cloud compression warnings, keyed by channel. Owned here rather than
    /// on the transcoding publisher so the warning has a single per-channel owner that
    /// outlives the publisher tasks (which come and go with the subscriber count), and is
    /// swept, replayed, and cleared exactly like [`Self::active_drop_statuses`].
    active_compression_warnings: parking_lot::Mutex<HashMap<ChannelId, ActiveCompressionWarning>>,
    /// The preferred encoder backend applied to published video tracks.
    /// [`VideoEncoderBackend::Auto`](super::gateway::VideoEncoderBackend::Auto) leaves the
    /// choice to libwebrtc.
    video_encoder: super::gateway::VideoEncoderBackend,
    /// The per-channel compression policy for transcoding `foxglove.PointCloud` channels
    /// to `foxglove.CompressedPointCloud` before delivery to participants. `None` applies
    /// the default: compress every compressible Lossy channel with the default options.
    point_cloud_compression: Option<Arc<dyn PointCloudCompressionPolicy>>,
}

impl Sink for RemoteAccessSession {
    fn id(&self) -> SinkId {
        self.sink_id
    }

    fn log(
        &self,
        channel: &RawChannel,
        msg: &[u8],
        metadata: &Metadata,
    ) -> std::result::Result<(), FoxgloveError> {
        let channel_id = channel.id();

        // Captured under the read lock and handled after the lock is released.
        let mut drop_report: Option<(OversizedDropReport, SmallVec<[ParticipantSid; 4]>)> = None;

        // Snapshot subscriber SIDs under the channel-registry read lock and
        // release it before resolving against the participant registry. A
        // same-identity reconnect arrives with a *different* `ParticipantSid`,
        // so a stale snapshotted SID resolves to `None` in the participant
        // registry rather than the new attempt.
        let reliable_sids = {
            let state = self.channel_registry.read();

            // Video track publisher: stays inside the state lock since the
            // publisher handle is not cloneable out of the map.
            if let Some(publisher) = state.get_video_publisher(&channel_id) {
                publisher.send(Bytes::copy_from_slice(msg), metadata.log_time);
            }

            // Point-cloud transcoding fully replaces the raw cloud: the compressed
            // payload is delivered asynchronously by the publisher's background task,
            // and the raw message is never sent. The publisher exists only while the
            // channel has data subscribers, so this never encodes for an empty audience.
            if let Some(publisher) = state.get_point_cloud_publisher(&channel_id) {
                publisher.send(Bytes::copy_from_slice(msg), metadata.log_time);
                return Ok(());
            }

            if !state.has_data_subscribers(&channel_id) {
                SmallVec::new()
            } else if state.qos_profile(&channel_id).reliability == Reliability::Reliable {
                state.data_subscriber_sids(&channel_id)
            } else {
                // Lossy channels: send via the data track inline, while we still
                // hold the state read lock.
                if let Some(track) = state.get_subscribed_data_track(&channel_id)
                    && let Err(report) = track.log(channel_id, msg, metadata)
                {
                    drop_report = Some((report, state.data_subscriber_sids(&channel_id)));
                }
                SmallVec::new()
            }
        };

        // Reliable channels: send MessageData via the control bytestream.
        // Batch-resolve SIDs so we take the registry lock once rather than
        // per-subscriber.
        if !reliable_sids.is_empty() {
            let message = MessageData::new(u64::from(channel_id), metadata.log_time, msg);
            let encoded = encode_binary_message(&message);
            for participant in self.participant_registry.resolve_sids(reliable_sids) {
                participant.send_control(encoded.clone());
            }
        }

        if let Some((report, subscriber_sids)) = drop_report {
            self.emit_drop_status(channel, report, subscriber_sids);
        }

        Ok(())
    }

    fn add_channels(&self, channels: &[&Arc<RawChannel>]) -> Option<Vec<ChannelId>> {
        let filtered: Vec<_> = channels
            .iter()
            .filter(|ch| {
                let Some(filter) = self.channel_filter.as_ref() else {
                    return true;
                };
                filter.should_subscribe(ch.descriptor())
            })
            .copied()
            .collect();

        if filtered.is_empty() {
            return None;
        }

        let mut advertise_msg = advertise::advertise_channels(filtered.iter().copied());
        if advertise_msg.channels.is_empty() {
            return None;
        }

        // Track advertised channels, detect video-capable ones, and classify QoS.
        let advertised_ids: std::collections::HashSet<u64> =
            advertise_msg.channels.iter().map(|ch| ch.id).collect();
        {
            let mut state = self.channel_registry.write();
            for &ch in &filtered {
                if advertised_ids.contains(&u64::from(ch.id())) {
                    state.insert_channel(ch);
                    // Classify QoS before compression/video decisions so Reliable can
                    // auto-suppress compression, and video can force Lossy.
                    let mut qos = self
                        .qos_classifier
                        .as_ref()
                        .map(|c| c.classify(ch.descriptor()))
                        .unwrap_or_default();
                    let video_schema =
                        resolve_video_input_schema(ch, self.suppress_video_transcode.as_deref());
                    if let Some(input_schema) = video_schema {
                        state.insert_video_schema(ch.id(), input_schema);
                    }
                    if video_schema.is_some() && qos.reliability == Reliability::Reliable {
                        warn!(
                            "Forcing QoS to Lossy for video channel {:?} (topic={}): \
                             Reliable delivery is not supported for video",
                            ch.id(),
                            ch.topic()
                        );
                        qos.reliability = Reliability::Lossy;
                    }
                    if let Some(config) = resolve_point_cloud_compression(
                        ch,
                        self.point_cloud_compression.as_deref(),
                        qos.reliability,
                    ) {
                        // Only record the configuration here: the transcoding publisher
                        // is created once the channel gains its first data subscriber,
                        // so encoding never runs for output nobody receives. Reliable
                        // channels never reach this path (see resolve). The topic is
                        // captured alongside the resolved config for viewer-facing warnings.
                        state.insert_point_cloud_compression(
                            ch.id(),
                            super::channel_registry::PointCloudCompressionState {
                                topic: ch.topic().to_string(),
                                config,
                            },
                        );
                    }
                    state.insert_qos_profile(ch.id(), qos);
                }
            }
            state.add_metadata_to_advertisement(&mut advertise_msg);
            state.rewrite_point_cloud_advertisements(&mut advertise_msg);
        }

        self.broadcast_advertisement(&advertise_msg);

        // Clients subscribe asynchronously.
        None
    }

    fn remove_channel(&self, channel: &RawChannel) {
        let _guard = self.subscription_lock.lock();
        let channel_id = channel.id();

        // Snapshot subscriber SIDs before removal; we'll resolve them to
        // `Client`s after via the registry.
        let subscriber_sids = self
            .channel_registry
            .read()
            .channel_subscriber_sids(&channel_id);

        if !self.channel_registry.write().remove_channel(channel_id) {
            return;
        }

        self.teardown_video_track(channel_id);
        self.stop_data_tracks(&[channel_id]);
        self.channel_registry
            .write()
            .remove_video_schema(&channel_id);

        let unadvertise = Unadvertise::new([u64::from(channel_id)]);
        self.broadcast_control(encode_json_message(&unadvertise));

        // Clear any oversized-drop warning for the removed channel.
        self.active_drop_statuses.lock().remove(&channel_id);
        self.broadcast_control(encode_json_message(&RemoveStatus::new([drop_status_id(
            channel_id,
        )])));

        // Clear any point-cloud compression warning for the removed channel.
        if self
            .active_compression_warnings
            .lock()
            .remove(&channel_id)
            .is_some()
        {
            self.broadcast_control(encode_json_message(&RemoveStatus::new([
                compression_status_id(channel_id),
            ])));
        }

        // Fire on_unsubscribe callbacks for subscribers of the removed channel.
        if let Some(listener) = &self.listener {
            let descriptor = channel.descriptor();
            for participant in self.participant_registry.resolve_sids(subscriber_sids) {
                let client = Client::new(
                    participant.client_id(),
                    participant.participant_id().clone(),
                );
                listener.on_unsubscribe(&client, descriptor);
            }
        }
    }

    fn auto_subscribe(&self) -> bool {
        false
    }
}

pub(super) struct SessionParams {
    pub(super) room: Room,
    pub(super) context: Weak<Context>,
    pub(super) channel_filter: Option<Arc<dyn SinkChannelFilter>>,
    pub(super) qos_classifier: Option<Arc<dyn QosClassifier>>,
    pub(super) suppress_video_transcode: Option<Arc<dyn SuppressVideoTranscode>>,
    pub(super) listener: Option<Arc<dyn Listener>>,
    pub(super) capabilities: Vec<Capability>,
    pub(super) supported_encodings: IndexSet<String>,
    pub(super) runtime: Handle,
    pub(super) cancellation_token: CancellationToken,
    pub(super) message_backlog_size: usize,
    pub(super) max_data_track_message_size: usize,
    pub(super) max_data_tracks: usize,
    pub(super) services: Arc<parking_lot::RwLock<ServiceMap>>,
    pub(super) connection_graph: Arc<parking_lot::Mutex<ConnectionGraph>>,
    pub(super) remote_access_session_id: Option<String>,
    pub(super) fetch_asset_handler: Option<Arc<dyn AssetHandler>>,
    pub(super) parameter_handler: Option<Arc<dyn ParameterHandler>>,
    pub(super) server_info: ServerInfo,
    pub(super) device_wait_for_viewer: Option<Duration>,
    pub(super) video_codec_override: Option<VideoCodec>,
    pub(super) video_encoder: super::gateway::VideoEncoderBackend,
    pub(super) point_cloud_compression: Option<Arc<dyn PointCloudCompressionPolicy>>,
}

impl RemoteAccessSession {
    pub(super) fn new(params: SessionParams) -> Arc<Self> {
        let (video_metadata_tx, video_metadata_rx) = tokio::sync::watch::channel(());
        let participant_registry = ParticipantRegistry::new(params.message_backlog_size);
        Arc::new_cyclic(|_weak_self| Self {
            weak_self: _weak_self.clone(),
            sink_id: SinkId::next(),
            room: Arc::new(params.room),
            context: params.context,
            remote_access_session_id: params.remote_access_session_id,
            channel_registry: RwLock::new(ChannelRegistry::new()),
            parameter_subscriptions: RwLock::new(ParameterSubscriptions::new()),
            channel_filter: params.channel_filter,
            qos_classifier: params.qos_classifier,
            suppress_video_transcode: params.suppress_video_transcode,
            listener: params.listener,
            capabilities: params.capabilities,
            fetch_asset_handler: params.fetch_asset_handler,
            parameter_handler: params.parameter_handler,
            runtime: params.runtime,
            cancellation_token: params.cancellation_token,
            subscription_lock: parking_lot::Mutex::new(()),
            video_metadata_tx,
            video_metadata_rx,
            services: params.services,
            supported_encodings: params.supported_encodings,
            rtt_tracker: parking_lot::Mutex::new(RttTracker::new("ping/pong")),
            ice_rtt_tracker: parking_lot::Mutex::new(RttTracker::new("ICE")),
            connection_graph: params.connection_graph,
            server_info: params.server_info,
            participant_registry,
            device_wait_for_viewer: params.device_wait_for_viewer,
            video_codec_override: params.video_codec_override,
            max_data_track_message_size: params.max_data_track_message_size,
            data_track_slots: parking_lot::Mutex::new(TrackSlots::new(params.max_data_tracks)),
            active_drop_statuses: parking_lot::Mutex::new(HashMap::new()),
            active_compression_warnings: parking_lot::Mutex::new(HashMap::new()),
            video_encoder: params.video_encoder,
            point_cloud_compression: params.point_cloud_compression,
        })
    }

    /// Returns true if the given capability is enabled for this session.
    fn has_capability(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    pub(super) fn remote_access_session_id(&self) -> Option<&str> {
        self.remote_access_session_id.as_deref()
    }

    pub(super) fn sink_id(&self) -> SinkId {
        self.sink_id
    }

    pub(super) fn room(&self) -> &Room {
        &self.room
    }

    fn stats(&self) -> SessionStats {
        let state = self.channel_registry.read();
        SessionStats {
            participants: self.participant_registry.participant_count(),
            subscriptions: state.subscription_count(),
            video_tracks: state.video_track_count(),
        }
    }

    /// Send an error status message to a participant.
    fn send_error(&self, participant: &Participant, message: String) {
        debug!("Sending error to {participant}: {message}");
        let status = Status::error(message);
        participant.send_control(encode_json_message(&status));
    }

    /// Send a warning status message to a participant.
    fn send_warning(&self, participant: &Participant, message: String) {
        debug!("Sending warning to {participant}: {message}");
        let status = Status::warning(message);
        participant.send_control(encode_json_message(&status));
    }

    /// Warn current data subscribers about a throttled oversized data-track drop.
    fn emit_drop_status(
        &self,
        channel: &RawChannel,
        report: OversizedDropReport,
        subscriber_sids: SmallVec<[ParticipantSid; 4]>,
    ) {
        let channel_id = channel.id();

        // Don't take `subscription_lock` here: listeners can synchronously log
        // from subscribe/unsubscribe callbacks while that lock is held. The
        // subscriber snapshot may be stale, but the status will be eventually
        // cleared by the sweeper.
        if !self.channel_registry.read().has_channel(&channel_id) {
            return;
        }
        self.active_drop_statuses.lock().insert(
            channel_id,
            ActiveDropStatus {
                last_report: std::time::Instant::now(),
                report,
            },
        );

        if subscriber_sids.is_empty() {
            return;
        }

        let status = build_drop_status(channel_id, channel.topic(), report);
        let encoded = encode_json_message(&status);
        for participant in self.participant_registry.resolve_sids(subscriber_sids) {
            participant.send_control(encoded.clone());
        }
    }

    /// Records and reports a point-cloud compression failure for a channel.
    ///
    /// The session owns the per-channel warning: it throttles the report to
    /// [`COMPRESSION_WARN_INTERVAL`], publishes to current data subscribers (replaying to
    /// late subscribers on subscribe), and clears it once failures stop (the sweeper) or
    /// the channel is unadvertised ([`Sink::remove_channel`]). The transcoding publisher
    /// holds no warning state of its own, so overlapping publisher generations across a
    /// resubscribe can't fight over the channel's single status.
    pub(super) fn report_compression_failure(&self, channel_id: ChannelId, message: String) {
        // Resolve subscribers before touching the warning map. A report with no data
        // subscribers means the publisher is being torn down — either the channel was
        // unadvertised, or the last subscriber left while this failure was in flight in
        // `spawn_blocking`. Recording it then would strand a warning for a channel with
        // no publisher and no viewers until the sweeper's quiet period, replaying it to
        // the next subscriber ahead of the fresh publisher's own verdict. A non-empty
        // subscriber list also implies the channel is still advertised, so this subsumes
        // the has-channel check.
        let subscriber_sids = self
            .channel_registry
            .read()
            .data_subscriber_sids(&channel_id);
        if subscriber_sids.is_empty() {
            return;
        }

        let now = std::time::Instant::now();
        {
            let mut warnings = self.active_compression_warnings.lock();
            if warnings
                .get(&channel_id)
                .is_some_and(|w| now.duration_since(w.last_report) < COMPRESSION_WARN_INTERVAL)
            {
                // A warning is already live and was reported within the throttle window.
                return;
            }
            warnings.insert(
                channel_id,
                ActiveCompressionWarning {
                    last_report: now,
                    message: message.clone(),
                },
            );
        }

        warn!("{message}");
        let status = Status::warning(message).with_id(compression_status_id(channel_id));
        let encoded = encode_json_message(&status);
        for participant in self.participant_registry.resolve_sids(subscriber_sids) {
            participant.send_control(encoded.clone());
        }
    }

    /// Delivers a transcoded `foxglove.CompressedPointCloud` message to the channel's
    /// current subscribers over the lossy data track.
    ///
    /// Called from the channel's background [`PointCloudPublisher`] task. Compression is
    /// never enabled for Reliable channels (they deliver the raw cloud on the control
    /// stream instead), so delivery always uses the data track. Mirrors the delivery
    /// logic of [`Sink::log`], re-resolving subscribers at delivery time.
    pub(super) fn deliver_transcoded_point_cloud(
        &self,
        channel_id: ChannelId,
        msg: &[u8],
        log_time: u64,
    ) {
        let metadata = Metadata { log_time };
        let mut drop_report: Option<(OversizedDropReport, SmallVec<[ParticipantSid; 4]>)> = None;

        {
            let state = self.channel_registry.read();
            if !state.has_data_subscribers(&channel_id) {
                return;
            }
            if state.qos_profile(&channel_id).reliability == Reliability::Reliable {
                // Publishers are never created for Reliable channels, so this is a bug;
                // delivering anyway would send a compressed payload on a channel whose
                // advertised schema is the raw `foxglove.PointCloud`. Drop the message
                // (panicking in debug builds).
                debug_assert!(false, "point-cloud publisher exists for Reliable channel");
                return;
            }
            if let Some(track) = state.get_subscribed_data_track(&channel_id)
                && let Err(report) = track.log(channel_id, msg, &metadata)
            {
                drop_report = Some((report, state.data_subscriber_sids(&channel_id)));
            }
        }

        if let Some((report, subscriber_sids)) = drop_report {
            let channel = self.channel_registry.read().get_channel(&channel_id);
            if let Some(channel) = channel {
                self.emit_drop_status(&channel, report, subscriber_sids);
            }
        }
    }

    /// Enqueue a control plane message for all currently connected participants.
    /// If a participant's queue is full, a reset is requested for that participant.
    fn broadcast_control(&self, data: Bytes) {
        for participant in self.participant_registry.collect_participants() {
            participant.send_control(data.clone());
        }
    }

    /// Watches for video metadata changes and re-advertises affected channels.
    ///
    /// Runs until the cancellation token fires.
    pub(super) async fn run_video_metadata_watcher(session: Arc<Self>) {
        let mut video_metadata: HashMap<ChannelId, VideoMetadata> = HashMap::new();
        let mut video_metadata_rx = session.video_metadata_rx.clone();
        loop {
            tokio::select! {
                biased;
                () = session.cancellation_token.cancelled() => break,
                Ok(()) = video_metadata_rx.changed() => {
                    session.republish_video_metadata(&mut video_metadata);
                }
            }
        }
    }

    /// Auto-clears viewer-facing channel warnings once a channel has been idle for the
    /// warning's quiet period: oversized-drop statuses after [`DROP_STATUS_QUIET_PERIOD`]
    /// without a drop, and point-cloud compression warnings after
    /// [`COMPRESSION_WARN_QUIET_PERIOD`] without a failure.
    ///
    /// Runs until the cancellation token fires.
    pub(super) async fn run_channel_warning_sweeper(session: Arc<Self>) {
        let mut interval = tokio::time::interval(WARNING_SWEEP_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = session.cancellation_token.cancelled() => break,
                _ = interval.tick() => {
                    session.sweep_expired_warnings(std::time::Instant::now());
                }
            }
        }
    }

    /// Clears channel-warning entries idle for at least their quiet period: oversized-drop
    /// statuses and point-cloud compression warnings.
    fn sweep_expired_warnings(&self, now: std::time::Instant) {
        let expired_drops = drain_expired_warnings(
            &mut self.active_drop_statuses.lock(),
            now,
            DROP_STATUS_QUIET_PERIOD,
            |status| status.last_report,
        );
        let mut ids: Vec<String> = expired_drops.iter().map(|id| drop_status_id(*id)).collect();

        let expired_compression = drain_expired_warnings(
            &mut self.active_compression_warnings.lock(),
            now,
            COMPRESSION_WARN_QUIET_PERIOD,
            |warning| warning.last_report,
        );
        ids.extend(
            expired_compression
                .iter()
                .map(|id| compression_status_id(*id)),
        );

        if ids.is_empty() {
            return;
        }
        self.broadcast_control(encode_json_message(&RemoveStatus::new(ids)));
    }

    /// Cancel the session's `CancellationToken`, signaling all session-scoped
    /// tasks to stop.
    pub(super) fn cancel(&self) {
        self.cancellation_token.cancel();
    }

    /// Shut down the session: cancel every participant's flush-task, await
    /// their completion, then close the LiveKit room in the background.
    ///
    /// The caller must ensure that `handle_room_events` has stopped so no new
    /// `remove_participant` / `reset_participant` calls can race with us.
    pub(super) async fn close(&self) {
        // Cancel flush-tasks and await them before tearing down the transport.
        // In-flight writes either complete or fail once `room.close()` runs.
        self.participant_registry.shutdown().await;

        // `Room::close()` has been seen hanging indefinitely, and `Room` has no `Drop` impl, so
        // the close must run to completion rather than be cancelled. Nothing downstream depends
        // on it finishing: a healthy close takes milliseconds, and if the old participant is
        // still in the room when we reconnect, the SFU evicts it as a duplicate identity.
        let room = self.room.clone();
        let session_id = self.remote_access_session_id().map(str::to_string);
        self.runtime.spawn(async move {
            match room.close().await {
                Ok(()) => info!(remote_access_session_id = session_id, "room closed"),
                Err(e) => error!(
                    remote_access_session_id = session_id,
                    error = %e,
                    "failed to close room: {e}",
                ),
            }
        });
    }

    /// Read framed messages from a client byte stream on the control channel.
    pub(super) async fn handle_byte_stream_from_client(
        self: &Arc<Self>,
        participant_identity: ParticipantIdentity,
        reader: ByteStreamReader,
    ) {
        let stream = reader.map(|result| result.map_err(std::io::Error::other));
        let mut reader = StreamReader::new(stream);

        loop {
            let mut header = [0u8; MESSAGE_FRAME_SIZE];
            let read_result = tokio::select! {
                () = self.cancellation_token.cancelled() => break,
                result = reader.read_exact(&mut header) => result,
            };
            match read_result {
                Ok(_) => {}
                Err(e) if is_expected_stream_end(&e) => {
                    debug!(
                        "byte stream for client {:?} ended: {:?}",
                        participant_identity, e
                    );
                    break;
                }
                Err(e) => {
                    error!(
                        "Error reading from byte stream for client {:?}: {:?}",
                        participant_identity, e
                    );
                    break;
                }
            }

            let opcode = header[0];
            let length =
                u32::from_le_bytes(header[1..MESSAGE_FRAME_SIZE].try_into().unwrap()) as usize;

            if length > MAX_MESSAGE_SIZE {
                error!(
                    "message too large ({length} bytes) from client {:?}, disconnecting",
                    participant_identity
                );
                return;
            }

            let mut payload = vec![0u8; length];
            let read_result = tokio::select! {
                () = self.cancellation_token.cancelled() => break,
                result = reader.read_exact(&mut payload) => result,
            };
            match read_result {
                Ok(_) => {}
                Err(e) if is_expected_stream_end(&e) => {
                    debug!(
                        "byte stream for client {:?} ended: {:?}",
                        participant_identity, e
                    );
                    break;
                }
                Err(e) => {
                    error!(
                        "Error reading from byte stream for client {:?}: {:?}",
                        participant_identity, e
                    );
                    break;
                }
            }

            if !self.handle_client_control_message(
                &participant_identity,
                opcode,
                Bytes::from(payload),
            ) {
                return;
            }
        }
    }

    /// Handle a single framed control channel message. Returns `false` if the byte stream
    /// should be closed (e.g. unrecognized opcode indicating a protocol mismatch).
    fn handle_client_control_message(
        self: &Arc<Self>,
        participant_identity: &ParticipantIdentity,
        opcode: u8,
        payload: Bytes,
    ) -> bool {
        const TEXT: u8 = OpCode::Text as u8;
        const BINARY: u8 = OpCode::Binary as u8;
        let client_msg = match opcode {
            TEXT => match std::str::from_utf8(&payload) {
                Ok(text) => ClientMessage::parse_json(text),
                Err(e) => {
                    error!("Invalid UTF-8 in text message: {e:?}");
                    return true;
                }
            },
            BINARY => ClientMessage::parse_binary(&payload[..]),
            _ => {
                error!(
                    "Unrecognized message opcode ({opcode}) received, you likely need to upgrade to a newer version of the Foxglove SDK"
                );
                return false;
            }
        };

        let client_msg = match client_msg {
            Ok(msg) => msg,
            Err(e) => {
                error!("failed to parse client message: {e:?}");
                return true;
            }
        };

        let Some(participant) = self
            .participant_registry
            .get_participant(participant_identity)
        else {
            error!("Unknown participant identity: {:?}", participant_identity);
            return false;
        };

        match client_msg {
            ClientMessage::Subscribe(msg) => {
                self.handle_client_subscribe(&participant, msg);
            }
            ClientMessage::Unsubscribe(msg) => {
                self.handle_client_unsubscribe(&participant, msg);
            }
            ClientMessage::Advertise(msg) => {
                self.handle_client_advertise(&participant, msg);
            }
            ClientMessage::Unadvertise(msg) => {
                self.handle_client_unadvertise(&participant, msg);
            }
            ClientMessage::MessageData(msg) => {
                self.handle_client_message_data(&participant, msg);
            }
            ClientMessage::FetchAsset(msg) => {
                self.handle_fetch_asset(&participant, msg.uri, msg.request_id);
            }
            ClientMessage::ServiceCallRequest(req) => {
                self.handle_service_call(&participant, req);
            }
            ClientMessage::GetParameters(msg) => {
                self.handle_get_parameters(&participant, msg.parameter_names, msg.id);
            }
            ClientMessage::SetParameters(msg) => {
                self.handle_set_parameters(&participant, msg.parameters, msg.id);
            }
            ClientMessage::SubscribeParameterUpdates(msg) => {
                self.handle_subscribe_parameter_updates(&participant, msg.parameter_names);
            }
            ClientMessage::UnsubscribeParameterUpdates(msg) => {
                self.handle_unsubscribe_parameter_updates(&participant, msg.parameter_names);
            }
            ClientMessage::Ping(msg) => {
                // Build pong payload: [appTimestamp: u64 LE][deviceTimestamp: u64 LE]
                let mut pong_payload = Vec::with_capacity(16);
                pong_payload.extend_from_slice(&msg.payload[..8]);
                pong_payload.extend_from_slice(&millis_since_epoch().to_le_bytes());
                let pong = Pong::new(&pong_payload);
                let framed = encode_binary_message(&pong);
                participant.send_control(framed);
            }
            ClientMessage::PingAck(ack) => {
                let now = millis_since_epoch();
                if now >= ack.device_timestamp {
                    let rtt_ms = (now - ack.device_timestamp) as f64;
                    self.rtt_tracker.lock().record_sample(rtt_ms);
                }
            }
            ClientMessage::SubscribeConnectionGraph => {
                self.handle_connection_graph_subscribe(&participant);
            }
            ClientMessage::UnsubscribeConnectionGraph => {
                self.handle_connection_graph_unsubscribe(&participant);
            }
            _ => {
                warn!("Unhandled client message: {client_msg:?}");
            }
        }
        true
    }

    /// Returns true if this participant's SID is still in the registry. The SID may have been
    /// removed if the participant has disconnected, or reconnected as a new session.
    ///
    /// Handlers that insert subscriptions and client advertisements (which are scoped to the
    /// participant session) must perform this check after acquiring [`Self::subscription_lock`].
    fn is_participant_registered(&self, participant: &Participant) -> bool {
        self.participant_registry
            .is_sid_registered(participant.participant_sid())
    }

    /// Subscribes the participant to the requested channels and notifies the listener.
    ///
    /// Channels the participant is already subscribed to are silently skipped.
    /// The context is notified only for channels gaining their first subscriber.
    fn handle_client_subscribe(
        self: &Arc<Self>,
        participant: &Arc<Participant>,
        msg: client::Subscribe,
    ) {
        let _guard = self.subscription_lock.lock();
        if !self.is_participant_registered(participant) {
            return;
        }

        // Collect new & modified subscriptions.
        //
        // If the client's subscription request is unsatisfiable, reject it with an error status
        // message. Note that when a re-subscription fails, we currently leave the original
        // subscription intact. In the future, we may choose to remove the original subscription.
        let mut channel_ids = SmallVec::<[ChannelId; 4]>::new();
        let mut video_channel_ids = SmallVec::<[ChannelId; 4]>::new();
        let mut data_channel_ids = SmallVec::<[ChannelId; 4]>::new();
        let state = self.channel_registry.read();
        for ch in &msg.channels {
            let channel_id = ChannelId::new(ch.id);
            if ch.request_video_track {
                if state.get_video_schema(&channel_id).is_some() {
                    video_channel_ids.push(channel_id);
                } else {
                    self.send_error(
                        participant,
                        format!("Channel {} does not support video transcoding", ch.id),
                    );
                    continue;
                }
            } else {
                data_channel_ids.push(channel_id);
            }
            channel_ids.push(channel_id);
        }
        drop(state);

        let mut state = self.channel_registry.write();
        let subscribe_result = state.subscribe(participant.participant_sid(), &channel_ids);
        let first_video_subscribed =
            state.subscribe_video(participant.participant_sid(), &video_channel_ids);
        let last_video_unsubscribed =
            state.unsubscribe_video(participant.participant_sid(), &data_channel_ids);
        let data_changes = state.update_data_subscribers(&channel_ids);
        drop(state);

        // Publishers must exist before `subscribe_channels` opens message flow to this
        // sink: a message logged in between would find no publisher and be delivered as a
        // raw `foxglove.PointCloud` on a channel advertised as `CompressedPointCloud`.
        self.start_point_cloud_publishers(&subscribe_result.first_subscribed);

        if !subscribe_result.first_subscribed.is_empty()
            && let Some(context) = self.context.upgrade()
        {
            context.subscribe_channels(self.sink_id, &subscribe_result.first_subscribed);
        }

        self.start_video_tracks(&first_video_subscribed);
        self.stop_video_tracks(&last_video_unsubscribed);
        self.stop_data_tracks(&data_changes.last_unsubscribed);

        if let Some(listener) = &self.listener
            && !subscribe_result.newly_subscribed_descriptors.is_empty()
        {
            let client = Client::new(
                participant.client_id(),
                participant.participant_id().clone(),
            );
            for descriptor in &subscribe_result.newly_subscribed_descriptors {
                listener.on_subscribe(&client, descriptor);
            }
        }

        // Replay active drop warnings to new data subscribers. This is important to ensure that
        // users are notified of drops in a timely fashion. Otherwise, they have to wait up to the
        // throttle period, which is deliberately quite long.
        //
        // Hold the map lock while queueing so the sweeper cannot clear first.
        {
            let statuses = self.active_drop_statuses.lock();
            if !statuses.is_empty() {
                for descriptor in &subscribe_result.newly_subscribed_descriptors {
                    if !data_channel_ids.contains(&descriptor.id()) {
                        continue;
                    }
                    if let Some(active) = statuses.get(&descriptor.id()) {
                        let status =
                            build_drop_status(descriptor.id(), descriptor.topic(), active.report);
                        participant.send_control(encode_json_message(&status));
                    }
                }
            }
        }

        // Replay active point-cloud compression warnings to new data subscribers, for the
        // same timeliness reason as drop warnings above.
        {
            let warnings = self.active_compression_warnings.lock();
            if !warnings.is_empty() {
                for descriptor in &subscribe_result.newly_subscribed_descriptors {
                    if !data_channel_ids.contains(&descriptor.id()) {
                        continue;
                    }
                    if let Some(active) = warnings.get(&descriptor.id()) {
                        let status = Status::warning(active.message.clone())
                            .with_id(compression_status_id(descriptor.id()));
                        participant.send_control(encode_json_message(&status));
                    }
                }
            }
        }

        // Replay data track limit warnings to new data subscribers.
        let waiting: SmallVec<[ChannelId; 4]> = {
            let slots = self.data_track_slots.lock();
            data_channel_ids
                .iter()
                .copied()
                .filter(|&channel_id| slots.is_waiting(channel_id))
                .collect()
        };
        for channel_id in waiting {
            if let Some(status) = self.data_track_limit_status(channel_id) {
                participant.send_control(encode_json_message(&status));
            }
        }

        // Started last, so that a channel that has to wait reports its warning once.
        self.start_data_tracks(&data_changes.first_subscribed);
    }

    /// Unsubscribes the participant from the requested channels and notifies the listener.
    ///
    /// Channels the participant was not subscribed to are silently skipped.
    /// The context is notified only for channels losing their last subscriber.
    fn handle_client_unsubscribe(
        self: &Arc<Self>,
        participant: &Participant,
        msg: client::Unsubscribe,
    ) {
        let _guard = self.subscription_lock.lock();
        let channel_ids: Vec<ChannelId> = msg
            .channel_ids
            .iter()
            .map(|&id| ChannelId::new(id))
            .collect();

        let mut state = self.channel_registry.write();
        let unsubscribe_result = state.unsubscribe(participant.participant_sid(), &channel_ids);
        let last_video_unsubscribed =
            state.unsubscribe_video(participant.participant_sid(), &channel_ids);
        let data_changes = state.update_data_subscribers(&channel_ids);
        debug_assert!(data_changes.first_subscribed.is_empty());
        drop(state);

        if !unsubscribe_result.last_unsubscribed.is_empty()
            && let Some(context) = self.context.upgrade()
        {
            context.unsubscribe_channels(self.sink_id, &unsubscribe_result.last_unsubscribed);
        }

        self.stop_video_tracks(&last_video_unsubscribed);
        self.stop_data_tracks(&data_changes.last_unsubscribed);
        self.stop_point_cloud_publishers(&unsubscribe_result.last_unsubscribed);

        if !unsubscribe_result
            .actually_unsubscribed_descriptors
            .is_empty()
        {
            // Clear warnings for channels this participant just stopped watching. The
            // map entry stays for any remaining subscribers; only this participant's copy
            // of the status is removed.
            let statuses = self.active_drop_statuses.lock();
            let ids_to_clear: SmallVec<[ChannelId; 4]> = unsubscribe_result
                .actually_unsubscribed_descriptors
                .iter()
                .map(|descriptor| descriptor.id())
                .filter(|id| statuses.contains_key(id))
                .collect();
            drop(statuses);
            if !ids_to_clear.is_empty() {
                let remove = RemoveStatus::new(ids_to_clear.iter().map(|id| drop_status_id(*id)));
                participant.send_control(encode_json_message(&remove));
            }

            {
                let warnings = self.active_compression_warnings.lock();
                let ids_to_clear: SmallVec<[ChannelId; 4]> = unsubscribe_result
                    .actually_unsubscribed_descriptors
                    .iter()
                    .map(|descriptor| descriptor.id())
                    .filter(|id| warnings.contains_key(id))
                    .collect();
                drop(warnings);
                if !ids_to_clear.is_empty() {
                    let remove =
                        RemoveStatus::new(ids_to_clear.iter().map(|id| compression_status_id(*id)));
                    participant.send_control(encode_json_message(&remove));
                }
            }

            let retracted: SmallVec<[String; 4]> = {
                let slots = self.data_track_slots.lock();
                unsubscribe_result
                    .actually_unsubscribed_descriptors
                    .iter()
                    .map(|descriptor| descriptor.id())
                    .filter(|&channel_id| slots.is_waiting(channel_id))
                    .map(data_track_limit_status_id)
                    .collect()
            };
            if !retracted.is_empty() {
                participant.send_control(encode_json_message(&RemoveStatus::new(retracted)));
            }

            if let Some(listener) = &self.listener {
                let client = Client::new(
                    participant.client_id(),
                    participant.participant_id().clone(),
                );
                for descriptor in &unsubscribe_result.actually_unsubscribed_descriptors {
                    listener.on_unsubscribe(&client, descriptor);
                }
            }
        }
    }

    fn handle_client_advertise(
        self: &Arc<Self>,
        participant: &Arc<Participant>,
        msg: client::Advertise<'_>,
    ) {
        // Serialize with remove_participant, which also holds this lock. Without it,
        // remove_participant can remove the participant from state between the point where
        // handle_client_message resolves the participant and the point where
        // insert_client_channel asserts its presence, causing a panic.
        let _guard = self.subscription_lock.lock();
        if !self.is_participant_registered(participant) {
            return;
        }

        if !self.has_capability(Capability::ClientPublish) {
            self.send_error(
                participant,
                "Server does not support clientPublish capability".to_string(),
            );
            return;
        }

        let client = Client::new(
            participant.client_id(),
            participant.participant_id().clone(),
        );

        for ch in msg.channels {
            let channel_id = ChannelId::new(ch.id.into());

            // Decode the schema, tolerating absent schemas. Even when binary schema
            // data is missing, preserve the schema_name so downstream consumers (e.g.
            // the ROS bridge) can identify the message type.
            let schema = match ch.decode_schema() {
                Ok(data) => Some(Schema {
                    name: ch.schema_name.to_string(),
                    encoding: ch.schema_encoding.as_deref().unwrap_or("").to_string(),
                    data: data.into(),
                }),
                Err(DecodeError::MissingSchema) if !ch.schema_name.is_empty() => Some(Schema {
                    name: ch.schema_name.to_string(),
                    encoding: ch.schema_encoding.as_deref().unwrap_or("").to_string(),
                    data: Vec::new().into(),
                }),
                Err(DecodeError::MissingSchema) => None,
                Err(e) => {
                    warn!(
                        "Failed to decode schema for advertised channel {}: {e:?}",
                        ch.id
                    );
                    self.send_error(
                        participant,
                        format!("Failed to decode schema for channel {}: {e}", ch.id),
                    );
                    continue;
                }
            };

            let descriptor = ChannelDescriptor::new(
                channel_id,
                ch.topic.to_string(),
                ch.encoding.to_string(),
                Default::default(),
                schema,
            );

            let inserted = self
                .channel_registry
                .write()
                .insert_client_channel(participant.participant_sid(), descriptor.clone());

            if !inserted {
                self.send_warning(
                    participant,
                    format!(
                        "Client is already advertising channel: {}; ignoring advertisement",
                        ch.id
                    ),
                );
                continue;
            }

            if let Some(listener) = &self.listener {
                listener.on_client_advertise(&client, &descriptor);
            }
        }
    }

    fn handle_client_unadvertise(&self, participant: &Arc<Participant>, msg: client::Unadvertise) {
        // Serialize with remove_participant, which also holds this lock. Without it,
        // remove_participant can race with this method and fire on_client_unadvertise for channels
        // it already cleaned up, causing a double invocation of the listener callback.
        let _guard = self.subscription_lock.lock();

        let client = Client::new(
            participant.client_id(),
            participant.participant_id().clone(),
        );

        for channel_id_raw in msg.channel_ids {
            let channel_id = ChannelId::new(channel_id_raw.into());
            let removed = self
                .channel_registry
                .write()
                .remove_client_channel(participant.participant_sid(), channel_id);

            match removed {
                None => debug!(
                    "Client is not advertising channel: {channel_id_raw}; ignoring unadvertisement"
                ),
                Some(descriptor) => {
                    if let Some(listener) = &self.listener {
                        listener.on_client_unadvertise(&client, &descriptor);
                    }
                }
            }
        }
    }

    /// Send an incompatible protocol version error to a participant that will not be added to the
    /// session. Opens a one-shot byte stream, writes the error status, and closes it.
    pub(super) async fn send_incompatible_version_error(
        &self,
        participant_id: &ParticipantIdentity,
        attributes: &std::collections::HashMap<String, String>,
    ) {
        let advertised = attributes
            .get(protocol_version::PROTOCOL_VERSION_ATTRIBUTE)
            .cloned()
            .unwrap_or_else(|| protocol_version::DEFAULT_PROTOCOL_VERSION.to_string());
        let message = format!(
            "Remote access protocol version {} is not compatible with this device (supported: {})",
            advertised,
            protocol_version::REMOTE_ACCESS_PROTOCOL_VERSION,
        );
        error!("{}", message);

        let stream = match self
            .room
            .local_participant()
            .stream_bytes(
                StreamByteOptions::new_with_topic(CONTROL_CHANNEL_TOPIC)
                    .with_destination_identity(participant_id.clone()),
            )
            .await
        {
            Ok(s) => s,
            Err(e) => {
                error!(
                    "failed to open error stream for incompatible participant {participant_id}: {e:?}"
                );
                return;
            }
        };

        let status = Status::error(message);
        if let Err(e) = stream.write(&encode_json_message(&status)).await {
            error!("failed to send incompatible version error to {participant_id}: {e:?}");
        }

        // Close the stream so the client receives the end of stream signal.
        // This is not required, if we just drop it LiveKit will spawn a task
        // to close the stream and send the signal anyway, but it's clearer to make it explicit.
        _ = stream.close().await;
    }

    fn handle_client_message_data(
        &self,
        participant: &Arc<Participant>,
        msg: client::MessageData<'_>,
    ) {
        if !self.has_capability(Capability::ClientPublish) {
            self.send_error(
                participant,
                "Server does not support clientPublish capability".to_string(),
            );
            return;
        }

        let channel_id = ChannelId::new(msg.channel_id.into());
        let descriptor = {
            let state = self.channel_registry.read();
            state
                .get_client_channel(participant.participant_sid(), channel_id)
                .cloned()
        };
        let Some(descriptor) = descriptor else {
            // If the participant was removed concurrently, don't send an error.
            if !self.is_participant_registered(participant) {
                return;
            }
            self.send_error(
                participant,
                format!("Client has not advertised channel: {}", msg.channel_id),
            );
            return;
        };
        if let Some(listener) = &self.listener {
            let client = Client::new(
                participant.client_id(),
                participant.participant_id().clone(),
            );
            listener.on_message_data(&client, &descriptor, &msg.data);
        }
    }

    /// Add a participant to the server, if it hasn't already been added.
    ///
    /// The caller is responsible for ensuring that this method is not called concurrently for the
    /// same participant identity.
    ///
    /// `participant_sid` is the LiveKit session ID of the specific connection
    /// instance being registered; it's stored on the `Participant` so a later
    /// `ParticipantDisconnected` event (or a flush-task failure) can be matched
    /// against this instance rather than the identity alone.
    ///
    /// `joined_at` is the LiveKit-assigned join timestamp (ms since epoch)
    /// for this connection instance; it lets the registry reject a
    /// same-identity registration whose `joined_at` is older than the
    /// currently stored one (out-of-order `ParticipantActive` for a
    /// superseded instance).
    ///
    /// When a participant is added, a ServerInfo message and channel Advertisement messages are
    /// immediately queued for transmission.
    ///
    /// If a participant for `participant_id` is already registered with the
    /// **same** `participant_sid`, this is a no-op (the same connection instance
    /// is being re-announced — nothing to do). If the registered instance
    /// has a different SID but a `joined_at` that is **later** than
    /// `joined_at`, the incoming registration is also a no-op: it's a
    /// reordered `ParticipantActive` for an instance the server has
    /// already superseded. Otherwise this is treated as a same-identity
    /// reconnect: the new control stream is opened, the prior registration
    /// is atomically replaced, and the prior participant's cleanup runs
    /// (so its subscriptions are torn down and listener `on_unsubscribe` /
    /// `on_client_unadvertise` callbacks fire). This handles the case where
    /// LiveKit emits the reconnect's `ParticipantActive` *before* the
    /// prior instance's `ParticipantDisconnected`.
    ///
    /// `protocol_version` is the participant's validated remote access protocol version; it
    /// selects whether channel advertisements carry inline schemas or a per-connection schema
    /// table.
    pub(super) async fn add_participant(
        self: &Arc<Self>,
        participant_id: ParticipantIdentity,
        participant_sid: ParticipantSid,
        joined_at: i64,
        protocol_version: &semver::Version,
    ) -> Result<(), Box<RemoteAccessError>> {
        // Gate on the registry *before* opening the stream: `stream_bytes`
        // is an RPC that should not be wasted on an already-registered
        // (identity, sid) pair, and equally not wasted on a stale incoming
        // instance the registry would reject. A different-SID hit with a
        // newer-or-equal `joined_at` means the registered instance is
        // older and we must fall through to open a stream for the new
        // instance.
        if let Some(existing) = self.participant_registry.get_participant(&participant_id) {
            if existing.participant_sid() == &participant_sid {
                return Ok(());
            }
            if existing.joined_at() > joined_at {
                info!(
                    remote_access_session_id = self.remote_access_session_id(),
                    participant_identity = %participant_id,
                    existing_sid = %existing.participant_sid(),
                    existing_joined_at = existing.joined_at(),
                    incoming_sid = %participant_sid,
                    incoming_joined_at = joined_at,
                    "skipping add_participant for stale instance (incoming joined_at precedes registered)",
                );
                return Ok(());
            }
        }

        let stream = self
            .room
            .local_participant()
            .stream_bytes(
                StreamByteOptions::new_with_topic(CONTROL_CHANNEL_TOPIC)
                    .with_destination_identity(participant_id.clone()),
            )
            .await
            .inspect_err(|e| {
                error!("failed to open control stream for {participant_id}: {e:?}");
            })?;

        // Encode the initial messages (server info + channel / service
        // advertisements) up front. The registry queues them on the
        // participant's control-plane channel before inserting the
        // participant into state, so these are the first bytes the viewer
        // receives.
        //
        // The schema table used for the initial advertisement becomes the
        // participant's table, so later advertisements only carry schemas it
        // has not yet received.
        let mut schema_table = protocol_version::supports_deduplicated_schemas(protocol_version)
            .then(SchemaTable::default);
        let mut initial_messages = vec![encode_json_message(&self.server_info)];
        initial_messages.extend(self.encode_channel_advertisements(schema_table.as_mut()));
        initial_messages.extend(self.encode_service_advertisements());

        info!(
            "registering participant {participant_id:?} with {} initial messages",
            initial_messages.len()
        );
        // Hold `subscription_lock` across the registry call + any cleanup
        // for a replaced prior, so a same-identity reconnect ordering is
        // serialized with concurrent subscribe / unsubscribe / remove paths.
        let _guard = self.subscription_lock.lock();
        let replaced = self.participant_registry.register_participant(
            participant_id.clone(),
            participant_sid.clone(),
            joined_at,
            schema_table,
            ParticipantWriter::Livekit(stream),
            &self.cancellation_token,
            initial_messages,
        );
        if let Some(prior) = replaced {
            info!(
                remote_access_session_id = self.remote_access_session_id(),
                participant_identity = %participant_id,
                prior_sid = %prior.participant_sid(),
                new_sid = %participant_sid,
                "replaced same-identity participant on out-of-order ParticipantActive (new connection instance superseded the prior one)",
            );
            self.run_participant_removal_cleanup(&prior);
        }
        Ok(())
    }

    /// Removes the participant whose stored LiveKit SID matches `target_sid`,
    /// running the full cleanup (listener callbacks, context unsubscribe,
    /// video track teardown, connection-graph update) when removal happens.
    /// Returns the removed `Arc<Participant>` (so callers can capture the
    /// identity for re-registration), or `None` if no participant with this
    /// SID is registered.
    ///
    /// SID-keyed: a `ParticipantDisconnected` for a prior instance can arrive
    /// after a same-identity reconnect has replaced it, but the reconnected
    /// instance has a *different* SID, so a stale removal misses here rather
    /// than tearing down the replacement. Callers handle the `None` case
    /// according to their context.
    pub(super) fn remove_participant(
        self: &Arc<Self>,
        target_sid: &ParticipantSid,
    ) -> Option<Arc<Participant>> {
        let _guard = self.subscription_lock.lock();
        let participant = self.participant_registry.remove_participant(target_sid)?;
        self.run_participant_removal_cleanup(&participant);
        Some(participant)
    }

    /// Runs the post-removal cleanup for `participant`: subscription sweep,
    /// context unsubscribe, video-track teardown, connection-graph update,
    /// and listener callbacks.
    ///
    /// Caller must hold `subscription_lock` and have already removed
    /// `participant` from the registry.
    fn run_participant_removal_cleanup(self: &Arc<Self>, participant: &Arc<Participant>) {
        let client_id = participant.client_id();
        let participant_id = participant.participant_id();
        let participant_sid = participant.participant_sid();
        let removed = self
            .channel_registry
            .write()
            .cleanup_for_removed_participant(participant_sid);
        let last_param_unsubscribed = self
            .parameter_subscriptions
            .write()
            .cleanup_for_removed_participant(participant_sid);

        // Listener / context / video-track / connection-graph aftercare.
        if !removed.last_unsubscribed.is_empty()
            && let Some(context) = self.context.upgrade()
        {
            context.unsubscribe_channels(self.sink_id, &removed.last_unsubscribed);
        }

        self.stop_video_tracks(&removed.last_video_unsubscribed);
        self.stop_data_tracks(&removed.last_data_unsubscribed);
        self.stop_point_cloud_publishers(&removed.last_unsubscribed);

        if !last_param_unsubscribed.is_empty()
            && let Some(listener) = &self.listener
        {
            listener.on_parameters_unsubscribe(last_param_unsubscribed);
        }

        if self.has_capability(Capability::ConnectionGraph) {
            let mut graph = self.connection_graph.lock();
            if graph.remove_subscriber(client_id)
                && !graph.has_subscribers()
                && let Some(listener) = &self.listener
            {
                listener.on_connection_graph_unsubscribe();
            }
        }

        if let Some(listener) = &self.listener {
            let client = Client::new(client_id, participant_id.clone());

            for descriptor in &removed.subscribed_descriptors {
                listener.on_unsubscribe(&client, descriptor);
            }

            for descriptor in &removed.client_channels {
                listener.on_client_unadvertise(&client, descriptor);
            }
        }
    }

    /// Listen for room events and dispatch them.
    ///
    /// Returns when the room is disconnected, the event stream ends, or the session has been
    /// idle (no active participants) for longer than `device_wait_for_viewer`.
    pub(super) async fn handle_room_events(
        self: &Arc<Self>,
        mut room_events: tokio::sync::mpsc::UnboundedReceiver<RoomEvent>,
    ) {
        let remote_access_session_id = self.remote_access_session_id();
        // Track when the room most recently had no active viewers. The idle countdown is
        // applied symmetrically to the initial join (in case a wake fires but the viewer
        // never arrives) and to the post-departure case ("after the last viewer leaves").
        // `device_wait_for_viewer` is sized large enough that the viewer has time to join
        // after a wake.
        let mut idle_since: Option<tokio::time::Instant> = None;
        loop {
            // Drain pending resets before waiting for events. This covers the case
            // where a `Notify::notified()` wakeup was lost due to `select!`
            // cancellation — the SIDs are still in the set even if the
            // notification was consumed by a dropped future.
            //
            // `handle_room_events` is the single task driving participant
            // membership during the session lifecycle, so the lookup inside
            // `reset_participant` cannot be invalidated before it runs. A
            // `ParticipantSid` no longer registered means the request is
            // stale — the participant was already removed and may have been
            // replaced by a reconnection that, by definition, has a different
            // SID; the staleness check inside `reset_participant` skips
            // those, avoiding a spurious teardown of the replacement.
            for sid in self.participant_registry.drain_pending_resets() {
                self.reset_participant(sid).await;
            }

            // Refresh the idle state based on current participant count.
            let active = self.participant_registry.participant_count();
            if active > 0 {
                idle_since = None;
            } else if idle_since.is_none() {
                idle_since = Some(tokio::time::Instant::now());
            }

            let idle_deadline = match (self.device_wait_for_viewer, idle_since) {
                (Some(wait), Some(since)) => Some(since + wait),
                _ => None,
            };

            tokio::select! {
                event = room_events.recv() => {
                    let Some(event) = event else { break };
                    if !self.handle_room_event(event).await {
                        return;
                    }
                }
                // Wake when new reset requests arrive.
                () = self.participant_registry.reset_notify().notified() => {}
                // Fire when the no-viewer grace period expires.
                () = async {
                    match idle_deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                } => {
                    info!(
                        remote_access_session_id,
                        "no active viewers within device_wait_for_viewer window; returning to dormant"
                    );
                    return;
                }
            }
        }
        warn!(
            remote_access_session_id,
            "stopped listening for room events"
        );
    }

    /// Handles a single room event. Returns `true` to keep the event loop running,
    /// or `false` to stop (e.g. on disconnect).
    async fn handle_room_event(self: &Arc<Self>, event: RoomEvent) -> bool {
        let remote_access_session_id = self.remote_access_session_id();
        match event {
            RoomEvent::ParticipantConnected(participant) => {
                info!(
                    remote_access_session_id,
                    participant_identity = %participant.identity(),
                    "participant connected to room (waiting for ParticipantActive)"
                );
            }
            RoomEvent::ParticipantActive(participant) => {
                let participant_identity = participant.identity();
                let Some(version) = protocol_version::check_participant_protocol_version(
                    &participant_identity,
                    &participant.attributes(),
                    remote_access_session_id,
                ) else {
                    self.send_incompatible_version_error(
                        &participant_identity,
                        &participant.attributes(),
                    )
                    .await;
                    return true;
                };
                let sid = participant.sid();
                let joined_at = participant.joined_at();
                info!(
                    remote_access_session_id,
                    participant_identity = %participant_identity,
                    sid = %sid,
                    joined_at,
                    version = %version,
                    "participant active in room"
                );
                if let Err(e) = self
                    .add_participant(participant_identity, sid, joined_at, &version)
                    .await
                {
                    error!(remote_access_session_id, error = %e, "failed to add participant: {e}");
                }
            }
            RoomEvent::ParticipantDisconnected(participant) => {
                let participant_identity = participant.identity();
                let sid = participant.sid();
                info!(
                    remote_access_session_id,
                    participant_identity = %participant_identity,
                    sid = %sid,
                    "participant disconnected from room"
                );
                // Match the disconnect against the specific LiveKit connection
                // instance we registered. If the stored `Participant` was added
                // for a *later* instance (same identity, different SID — a
                // reconnect we already reset to), the SID-keyed remove misses
                // and returns `None`: this event is stale and its target is
                // already gone.
                self.remove_participant(&sid);
            }
            RoomEvent::DataReceived {
                payload: _,
                topic,
                kind: _,
                participant: _,
            } => {
                info!(remote_access_session_id, "data received: {:?}", topic);
            }
            RoomEvent::ByteStreamOpened {
                reader,
                topic,
                participant_identity,
            } => {
                info!(
                    remote_access_session_id,
                    participant_identity = %participant_identity,
                    topic = %topic,
                    "byte stream opened from participant"
                );
                if let Some(reader) = reader.take() {
                    if topic == CONTROL_CHANNEL_TOPIC {
                        let session = self.clone();
                        tokio::spawn(async move {
                            session
                                .handle_byte_stream_from_client(participant_identity, reader)
                                .await;
                        });
                    } else {
                        warn!(
                            "ignoring unexpected byte stream topic from {:?}: {:?}",
                            participant_identity, topic
                        );
                    }
                }
            }
            RoomEvent::ConnectionStateChanged(state) => {
                info!(
                    remote_access_session_id,
                    state = ?state,
                    "connection state changed"
                );
            }
            RoomEvent::Reconnecting => {
                info!(remote_access_session_id, "reconnecting to room");
            }
            RoomEvent::Reconnected => {
                info!(remote_access_session_id, "reconnected to room");
            }
            RoomEvent::ConnectionQualityChanged {
                quality,
                participant,
            } => {
                info!(
                    remote_access_session_id,
                    participant = %participant.identity(),
                    quality = ?quality,
                    "connection quality changed"
                );
            }
            RoomEvent::TrackSubscriptionFailed {
                participant,
                error,
                track_sid,
            } => {
                warn!(
                    remote_access_session_id,
                    participant = %participant.identity(),
                    track_sid = %track_sid,
                    error = %error,
                    "track subscription failed: {error}"
                );
            }
            RoomEvent::LocalTrackPublished {
                publication,
                track: _,
                participant: _,
            } => {
                info!(
                    remote_access_session_id,
                    track_sid = %publication.sid(),
                    track_name = %publication.name(),
                    "local track published"
                );
            }
            RoomEvent::LocalTrackUnpublished {
                publication,
                participant: _,
            } => {
                info!(
                    remote_access_session_id,
                    track_sid = %publication.sid(),
                    track_name = %publication.name(),
                    "local track unpublished"
                );
            }
            RoomEvent::TrackSubscribed {
                track: _,
                publication,
                participant,
            } => {
                info!(
                    remote_access_session_id,
                    participant = %participant.identity(),
                    track_sid = %publication.sid(),
                    track_name = %publication.name(),
                    "remote track subscribed"
                );
            }
            RoomEvent::TrackUnsubscribed {
                track: _,
                publication,
                participant,
            } => {
                info!(
                    remote_access_session_id,
                    participant = %participant.identity(),
                    track_sid = %publication.sid(),
                    track_name = %publication.name(),
                    "remote track unsubscribed"
                );
            }
            RoomEvent::TrackMuted {
                participant,
                publication,
            } => {
                info!(
                    remote_access_session_id,
                    participant = %participant.identity(),
                    track_sid = %publication.sid(),
                    track_name = %publication.name(),
                    "track muted"
                );
            }
            RoomEvent::TrackUnmuted {
                participant,
                publication,
            } => {
                info!(
                    remote_access_session_id,
                    participant = %participant.identity(),
                    track_sid = %publication.sid(),
                    track_name = %publication.name(),
                    "track unmuted"
                );
            }
            RoomEvent::Disconnected { reason } => {
                info!(
                    remote_access_session_id,
                    reason = reason.as_str_name(),
                    "disconnected from room, will attempt to reconnect"
                );
                return false;
            }
            _ => {
                trace!(remote_access_session_id, "room event: {:?}", event);
            }
        }
        true
    }

    /// Tears down a participant and re-initializes it with a fresh control stream.
    ///
    /// This is the recovery path when a control stream write fails: since in-flight
    /// messages may also have been lost, we remove the participant (cleaning up
    /// subscriptions) and re-add it. This opens a fresh stream and re-sends `ServerInfo`
    /// and all advertisements — identical to the normal disconnect/reconnect flow.
    ///
    /// # Interaction with `ParticipantDisconnected`
    ///
    /// Write failures often coincide with participant disconnection. When that happens,
    /// both a reset notification and a `ParticipantDisconnected` event may be in flight.
    /// We guard against the common case by checking `remote_participants()` after
    /// removing: if LiveKit has already removed the participant, we skip the re-add
    /// and let the normal `ParticipantConnected` flow handle any future reconnection.
    /// Without this guard, re-adding would open a fresh stream whose first write would
    /// also fail, re-triggering the reset in an infinite loop.
    ///
    /// This is a best-effort check (TOCTOU): the participant could disconnect between
    /// the check and the `stream_bytes` call inside `add_participant`. In that narrow
    /// window, `add_participant` may open a dead stream, but the subsequent
    /// `ParticipantDisconnected` event will clean it up. This is harmless — just a
    /// wasted `stream_bytes` call and a log line.
    async fn reset_participant(self: &Arc<Self>, target_sid: ParticipantSid) {
        let remote_access_session_id = self.remote_access_session_id();

        // Remove by SID and capture identity from the returned participant.
        // The SID identifies the exact instance that requested the reset, so
        // a same-identity reconnect (which has a different SID) won't match
        // — `None` is the staleness filter.
        let Some(participant) = self.remove_participant(&target_sid) else {
            info!(
                remote_access_session_id,
                participant_sid = %target_sid,
                "reset requested for already-removed participant; skipping",
            );
            return;
        };
        let participant_id = participant.participant_id().clone();
        drop(participant);

        // Best-effort guard: skip re-add if LiveKit has already removed the participant
        // (e.g., because the underlying WebRTC connection dropped). In that case, the
        // `ParticipantDisconnected` event is already queued and a future reconnect will
        // go through the normal `ParticipantConnected` → `add_participant` path.
        //
        // If a new instance has already reconnected under the same identity,
        // its SID, attributes, and `joined_at` are what we re-register with
        // — so that (a) a later stale `ParticipantDisconnected` for the
        // *old* instance's SID won't match and tear down this
        // re-registration, (b) a protocol-version change between instances
        // is honoured rather than assumed-unchanged, and (c) the registry's
        // `joined_at` monotonicity check sees a value tied to this specific
        // instance.
        let Some((sid, attributes, joined_at)) = self
            .room
            .remote_participants()
            .get(&participant_id)
            .map(|p| (p.sid(), p.attributes(), p.joined_at()))
        else {
            info!(
                remote_access_session_id,
                participant_identity = %participant_id,
                "participant already left room, skipping re-add after control-plane failure",
            );
            return;
        };

        // Re-validate the protocol version against the freshly-queried
        // attributes. A same-identity reconnect could in principle bring a
        // different protocol version; trust the fresh value, just like we
        // trust the fresh SID.
        let Some(version) = protocol_version::check_participant_protocol_version(
            &participant_id,
            &attributes,
            remote_access_session_id,
        ) else {
            self.send_incompatible_version_error(&participant_id, &attributes)
                .await;
            return;
        };

        warn!(
            remote_access_session_id,
            participant_identity = %participant_id,
            sid = %sid,
            joined_at,
            version = %version,
            "resetting participant after control-plane failure",
        );
        if let Err(e) = self
            .add_participant(participant_id, sid, joined_at, &version)
            .await
        {
            error!(
                remote_access_session_id,
                error = %e,
                "failed to re-add participant after reset: {e}",
            );
        }
    }

    /// Periodically logs session statistics for monitoring and debugging.
    pub(super) async fn log_periodic_stats(&self) {
        let remote_access_session_id = self.remote_access_session_id();
        let period = Duration::from_secs(30);
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let stats = self.stats();
            let connection_quality = self.room.local_participant().connection_quality();
            let (total_video_bytes_sent, ice_rtt_ms) = match self.room.get_stats().await {
                Ok(stats) => {
                    let total_video_bytes_sent = stats
                        .publisher_stats
                        .iter()
                        .filter_map(|s| match s {
                            libwebrtc::stats::RtcStats::OutboundRtp(rtp)
                                if rtp.stream.kind == "video" =>
                            {
                                Some(rtp.sent.bytes_sent)
                            }
                            _ => None,
                        })
                        .sum::<u64>();
                    let ice_rtt_ms = stats
                        .publisher_stats
                        .iter()
                        .filter_map(|s| match s {
                            libwebrtc::stats::RtcStats::CandidatePair(cp)
                                if cp.candidate_pair.nominated =>
                            {
                                Some(cp.candidate_pair.current_round_trip_time * 1000.0)
                            }
                            _ => None,
                        })
                        .next();
                    (Some(total_video_bytes_sent), ice_rtt_ms)
                }
                Err(e) => {
                    warn!(remote_access_session_id, error = %e, "failed to get room stats: {e}");
                    (None, None)
                }
            };
            if let Some(rtt_ms) = ice_rtt_ms {
                self.ice_rtt_tracker.lock().record_sample(rtt_ms);
            }
            info!(
                remote_access_session_id,
                participants = stats.participants,
                subscriptions = stats.subscriptions,
                video_tracks = stats.video_tracks,
                total_video_bytes_sent,
                connection_quality = ?connection_quality,
                "periodic stats"
            );
        }
    }

    /// Returns the currently-cached channel advertisements encoded as a single
    /// framed control-plane message, or `None` if no channels are advertised.
    ///
    /// With a `schema_table`, schemas are deduplicated against (and recorded in) the table;
    /// otherwise they are inlined into each channel.
    fn encode_channel_advertisements(
        &self,
        schema_table: Option<&mut SchemaTable>,
    ) -> Option<Bytes> {
        let state = self.channel_registry.read();
        let msg = state.with_channels(|channels| {
            let msg = advertise::advertise_channels(channels.values());
            if msg.channels.is_empty() {
                return None;
            }
            let mut msg = msg.into_owned();
            state.add_metadata_to_advertisement(&mut msg);
            state.rewrite_point_cloud_advertisements(&mut msg);
            Some(msg)
        })??;
        match schema_table {
            Some(schema_table) => Some(encode_json_message(&schema_table.deduplicate(&msg))),
            None => Some(encode_json_message(&msg)),
        }
    }

    /// Enqueue a channel advertisement for all currently connected participants, in the shape
    /// each participant's protocol version accepts.
    fn broadcast_advertisement(&self, advertise: &advertise::Advertise<'_>) {
        let inline_encoded = OnceCell::new();
        for participant in self.participant_registry.collect_participants() {
            participant.send_advertisement(advertise, &inline_encoded);
        }
    }

    /// Returns the currently-cached service advertisements encoded as a single
    /// framed control-plane message, or `None` if no services are registered.
    fn encode_service_advertisements(&self) -> Option<Bytes> {
        let services: Vec<_> = self.services.read().values().cloned().collect();
        build_advertise_services_msg(&services).map(|msg| encode_json_message(&msg))
    }

    /// Broadcasts service advertisements for the given service IDs to all connected participants.
    pub(super) fn advertise_new_services(&self, service_ids: &[ServiceId]) {
        let services: Vec<_> = {
            let services = self.services.read();
            service_ids
                .iter()
                .filter_map(|id| services.get_by_id(*id))
                .collect()
        };
        if let Some(msg) = build_advertise_services_msg(&services) {
            self.broadcast_control(encode_json_message(&msg));
        }
    }

    /// Broadcasts service unadvertisements for the given service IDs to all connected participants.
    pub(super) fn unadvertise_services(&self, service_ids: &[ServiceId]) {
        let msg = UnadvertiseServices::new(service_ids.iter().copied().map(u32::from));
        self.broadcast_control(encode_json_message(&msg));
    }

    /// Handle a service call request from a client.
    fn handle_service_call(&self, participant: &Arc<Participant>, req: client::ServiceCallRequest) {
        let service_id = ServiceId::new(req.service_id);
        let call_id = CallId::new(req.call_id);

        if !self.has_capability(Capability::Services) {
            self.send_service_call_failure(
                participant,
                service_id,
                call_id,
                "Server does not support services",
            );
            return;
        }

        // Lookup the requested service handler.
        let Some(service) = self.services.read().get_by_id(service_id) else {
            self.send_service_call_failure(participant, service_id, call_id, "Unknown service");
            return;
        };

        // If this service declared a request encoding, ensure that it matches. Otherwise, ensure
        // that the request encoding is in the server's global list of supported encodings.
        if !service
            .request_encoding()
            .map(|e| e == req.encoding.as_ref())
            .unwrap_or_else(|| self.supported_encodings.contains(req.encoding.as_ref()))
        {
            self.send_service_call_failure(
                participant,
                service_id,
                call_id,
                "Unsupported encoding",
            );
            return;
        }

        // Acquire the semaphore, or reject if there are too many concurrent requests.
        let Some(guard) = participant.service_call_sem().try_acquire() else {
            self.send_service_call_failure(participant, service_id, call_id, "Too many requests");
            return;
        };

        let encoding = service
            .response_encoding()
            .unwrap_or(req.encoding.as_ref())
            .to_string();

        let responder =
            super::service::new_responder(participant, service_id, call_id, encoding, guard);
        let request = crate::remote_common::service::Request::new(
            service.clone(),
            participant.client_id(),
            call_id,
            req.encoding.into_owned(),
            req.payload.into_owned().into(),
        );

        service.call(request, responder);
    }

    /// Sends a service call failure message to a participant.
    fn send_service_call_failure(
        &self,
        participant: &Arc<Participant>,
        service_id: ServiceId,
        call_id: CallId,
        message: &str,
    ) {
        let failure = ServiceCallFailure {
            service_id: service_id.into(),
            call_id: call_id.into(),
            message: message.to_string(),
        };
        participant.send_control(encode_json_message(&failure));
    }

    /// Handle a fetch asset request from a client.
    fn handle_fetch_asset(&self, participant: &Arc<Participant>, uri: String, request_id: u32) {
        if !self.has_capability(Capability::Assets) {
            self.send_error(
                participant,
                "Server does not support assets capability".to_string(),
            );
            return;
        }

        let Some(guard) = participant.fetch_asset_sem().try_acquire() else {
            participant.send_asset_error("Too many concurrent fetch asset requests", request_id);
            return;
        };

        let handler = self.fetch_asset_handler.as_ref().expect(
            "Gateway advertised the Assets capability without providing a handler; \
             this should have been caught in Gateway::start()",
        );
        let client = AnyClient::from_remote_access(Client::with_sender(
            participant.client_id(),
            participant.participant_id().clone(),
            participant,
        ));
        let responder = AssetResponder::new(client, request_id, guard);
        handler.fetch(uri, responder);
    }

    /// Handle a `GetParameters` request from a client.
    fn handle_get_parameters(
        &self,
        participant: &Arc<Participant>,
        param_names: Vec<String>,
        request_id: Option<String>,
    ) {
        if !self.has_capability(Capability::Parameters) {
            self.send_error(
                participant,
                "Server does not support parameters capability".into(),
            );
            return;
        }

        // ParameterHandler takes precedence over the deprecated Listener parameter callbacks.
        if let Some(handler) = self.parameter_handler.as_ref() {
            let Some(guard) = participant.parameter_sem().try_acquire() else {
                self.send_error(participant, "Too many concurrent parameter requests".into());
                return;
            };
            let client = AnyClient::from_remote_access(Client::with_sender(
                participant.client_id(),
                participant.participant_id().clone(),
                participant,
            ));
            let responder = GetParametersResponder::new(client.clone(), request_id.clone(), guard);
            handler.get(client, param_names, request_id, responder);
            return;
        }

        #[allow(deprecated)]
        if let Some(listener) = self.listener.as_ref() {
            let client = Client::new(
                participant.client_id(),
                participant.participant_id().clone(),
            );
            let parameters =
                listener.on_get_parameters(&client, param_names, request_id.as_deref());
            self.send_parameter_values(participant, parameters, request_id);
        }
    }

    /// Handle a `SetParameters` request from a client.
    fn handle_set_parameters(
        &self,
        participant: &Arc<Participant>,
        parameters: Vec<Parameter>,
        request_id: Option<String>,
    ) {
        if !self.has_capability(Capability::Parameters) {
            self.send_error(
                participant,
                "Server does not support parameters capability".into(),
            );
            return;
        }

        // ParameterHandler takes precedence over the deprecated Listener parameter callbacks.
        if let Some(handler) = self.parameter_handler.as_ref() {
            let Some(guard) = participant.parameter_sem().try_acquire() else {
                self.send_error(participant, "Too many concurrent parameter requests".into());
                return;
            };
            let client = AnyClient::from_remote_access(Client::with_sender(
                participant.client_id(),
                participant.participant_id().clone(),
                participant,
            ));
            let responder = SetParametersResponder::new(client.clone(), request_id.clone(), guard);
            handler.set(client, parameters, request_id, responder);
            return;
        }

        #[allow(deprecated)]
        let updated_parameters = if let Some(listener) = self.listener.as_ref() {
            let client = Client::new(
                participant.client_id(),
                participant.participant_id().clone(),
            );
            let updated = listener.on_set_parameters(&client, parameters, request_id.as_deref());

            // Send the updated parameters back to the requesting client if `request_id` is set.
            if request_id.is_some() {
                self.send_parameter_values(participant, updated.clone(), request_id);
            }
            updated
        } else {
            parameters
        };
        self.publish_parameter_values(updated_parameters);
    }

    /// Handle a `SubscribeParameterUpdates` request from a client.
    fn handle_subscribe_parameter_updates(
        &self,
        participant: &Arc<Participant>,
        names: Vec<String>,
    ) {
        if !self.has_capability(Capability::Parameters) {
            self.send_error(
                participant,
                "Server does not support parametersSubscribe capability".into(),
            );
            return;
        }
        let _guard = self.subscription_lock.lock();
        if !self.is_participant_registered(participant) {
            return;
        }

        let new_names = self
            .parameter_subscriptions
            .write()
            .subscribe(participant.participant_sid(), names);
        if !new_names.is_empty()
            && let Some(listener) = &self.listener
        {
            listener.on_parameters_subscribe(new_names);
        }
    }

    /// Handle an `UnsubscribeParameterUpdates` request from a client.
    fn handle_unsubscribe_parameter_updates(
        &self,
        participant: &Arc<Participant>,
        names: Vec<String>,
    ) {
        if !self.has_capability(Capability::Parameters) {
            self.send_error(
                participant,
                "Server does not support parametersSubscribe capability".into(),
            );
            return;
        }
        let _guard = self.subscription_lock.lock();
        let old_names = self
            .parameter_subscriptions
            .write()
            .unsubscribe(participant.participant_sid(), names);
        if !old_names.is_empty()
            && let Some(listener) = &self.listener
        {
            listener.on_parameters_unsubscribe(old_names);
        }
    }

    /// Send a `ParameterValues` message to a specific participant.
    fn send_parameter_values(
        &self,
        participant: &Arc<Participant>,
        parameters: Vec<Parameter>,
        request_id: Option<String>,
    ) {
        let mut msg = ParameterValues::new(parameters.into_iter().filter(|p| p.value.is_some()));
        if let Some(id) = request_id {
            msg = msg.with_id(id);
        }
        participant.send_control(encode_json_message(&msg));
    }

    /// Publish parameter values to all participants subscribed to those parameters.
    pub(super) fn publish_parameter_values(&self, parameters: Vec<Parameter>) {
        if !self.has_capability(Capability::Parameters) {
            error!("Server does not support parameters capability");
            return;
        }

        // Collect the per-participant messages, then send them after the locks
        // are released to minimize lock scope.
        let participants = self.participant_registry.collect_participants();
        let to_send: Vec<(Arc<Participant>, Bytes)> = {
            let subs = self.parameter_subscriptions.read();
            participants
                .into_iter()
                .filter_map(|participant| {
                    let filtered: Vec<_> = parameters
                        .iter()
                        .filter(|p| {
                            subs.subscribers(&p.name)
                                .is_some_and(|sids| sids.contains(participant.participant_sid()))
                        })
                        .cloned()
                        .collect();

                    if filtered.is_empty() {
                        return None;
                    }

                    let msg =
                        ParameterValues::new(filtered.into_iter().filter(|p| p.value.is_some()));
                    Some((participant, encode_json_message(&msg)))
                })
                .collect()
        };

        for (participant, data) in to_send {
            participant.send_control(data);
        }
    }

    /// Publish a status message to all connected participants.
    pub(super) fn publish_status(&self, status: Status) {
        self.broadcast_control(encode_json_message(&status));
    }

    /// Send a status message to the participant with the given client ID, if it is connected.
    ///
    /// This must not take `subscription_lock`, because listeners may call it from callbacks that
    /// run while that lock is held, such as `on_client_advertise`.
    pub(super) fn send_status(&self, client_id: ClientId, status: Status) {
        let Some(participant) = self
            .participant_registry
            .get_participant_by_client_id(client_id)
        else {
            debug!("Client {client_id} not connected, dropping status message");
            return;
        };
        participant.send_control(encode_json_message(&status));
    }

    /// Remove status messages by ID from all connected participants.
    pub(super) fn remove_status(&self, status_ids: Vec<String>) {
        let message = RemoveStatus::new(status_ids);
        self.broadcast_control(encode_json_message(&message));
    }

    /// Handle a `SubscribeConnectionGraph` message from a client.
    fn handle_connection_graph_subscribe(&self, participant: &Arc<Participant>) {
        if !self.has_capability(Capability::ConnectionGraph) {
            self.send_error(
                participant,
                "Server does not support connection graph capability".to_string(),
            );
            return;
        }

        let encoded = {
            let mut graph = self.connection_graph.lock();
            let first = !graph.has_subscribers();
            if !graph.add_subscriber(participant.client_id()) {
                debug!(
                    "Participant {} is already subscribed to connection graph updates",
                    participant,
                );
                return;
            }

            if first && let Some(listener) = &self.listener {
                listener.on_connection_graph_subscribe();
            }

            encode_json_message(&graph.as_initial_update())
        };

        participant.send_control(encoded);
    }

    /// Handle an `UnsubscribeConnectionGraph` message from a client.
    fn handle_connection_graph_unsubscribe(&self, participant: &Arc<Participant>) {
        if !self.has_capability(Capability::ConnectionGraph) {
            self.send_error(
                participant,
                "Server does not support connection graph capability".to_string(),
            );
            return;
        }

        let mut graph = self.connection_graph.lock();
        if !graph.remove_subscriber(participant.client_id()) {
            debug!(
                "Participant {} is already unsubscribed from connection graph updates",
                participant,
            );
            return;
        }

        if !graph.has_subscribers()
            && let Some(listener) = &self.listener
        {
            listener.on_connection_graph_unsubscribe();
        }
    }

    /// Replaces the connection graph and sends updates to subscribed participants.
    pub(super) fn replace_connection_graph(&self, replacement_graph: ConnectionGraph) {
        let mut graph = self.connection_graph.lock();
        let update = graph.update(replacement_graph);
        let encoded = encode_json_message(&update);
        for participant in self.participant_registry.collect_participants() {
            if graph.is_subscriber(participant.client_id()) {
                participant.send_control(encoded.clone());
            }
        }
    }

    /// Check video publishers for metadata changes and re-advertise affected channels.
    ///
    /// Called from `run_video_metadata_watcher` when `video_metadata_rx` signals a change. Compares each
    /// publisher's current metadata against what was last advertised, updates session state for
    /// any changes, and broadcasts re-advertise messages to participants.
    fn republish_video_metadata(&self, advertised: &mut HashMap<ChannelId, VideoMetadata>) {
        // Collect channels whose video metadata has changed.
        let changed: SmallVec<[ChannelId; 4]> = {
            let state = self.channel_registry.read();
            state
                .iter_video_publishers()
                .filter_map(|(&channel_id, publisher)| {
                    let guard = publisher.metadata();
                    let current = guard.as_deref()?;
                    if advertised.get(&channel_id) == Some(current) {
                        return None;
                    }
                    advertised.insert(channel_id, current.clone());
                    Some(channel_id)
                })
                .collect()
        };
        if changed.is_empty() {
            return;
        }

        // Update session state and build the re-advertise message.
        let advertise_msg = {
            let mut state = self.channel_registry.write();
            // Only insert metadata for channels that still exist, guarding against
            // a channel being removed between the read and write locks.
            for &channel_id in &changed {
                if let Some(meta) = advertised.get(&channel_id)
                    && state.has_channel(&channel_id)
                {
                    state.insert_video_metadata(channel_id, meta.clone());
                }
            }
            state.with_channels(|channels| {
                let chans = changed.iter().filter_map(|id| channels.get(id));
                let msg = advertise::advertise_channels(chans);
                if msg.channels.is_empty() {
                    return None;
                }
                let mut msg = msg.into_owned();
                state.add_metadata_to_advertisement(&mut msg);
                Some(msg)
            })
        };

        if let Some(Some(msg)) = advertise_msg {
            self.broadcast_advertisement(&msg);
        }
    }

    /// Start video tracks for first-subscribed channels that have video schemas.
    /// Each track is named video-ch-{channel_id}.
    ///
    /// Caller must hold `subscription_lock`.
    fn start_video_tracks(self: &Arc<Self>, first_subscribed: &[ChannelId]) {
        let to_start: SmallVec<[(ChannelId, VideoInputSchema); 4]> = {
            let state = self.channel_registry.read();
            first_subscribed
                .iter()
                .filter_map(|&channel_id| {
                    let input_schema = state.get_video_schema(&channel_id)?;
                    Some((channel_id, input_schema))
                })
                .collect()
        };

        for (channel_id, input_schema) in to_start {
            let video_source = NativeVideoSource::default();
            let publisher = Arc::new(VideoPublisher::new(
                video_source.clone(),
                input_schema,
                self.video_metadata_tx.clone(),
            ));
            let expected_publisher = publisher.clone();

            self.channel_registry
                .write()
                .insert_video_publisher(channel_id, publisher);

            let track_name = format!("video-ch-{}", u64::from(channel_id));
            let track = LocalVideoTrack::create_video_track(
                &track_name,
                RtcVideoSource::Native(video_source),
            );

            let local_participant = self.room.local_participant().clone();
            let session = self.clone();
            tokio::spawn(async move {
                let local_track = LocalTrack::Video(track);
                // See `DEFAULT_VIDEO_CODEC` for the rationale behind the per-OS default.
                //
                // Disable simulcast. We expect viewers will be mostly homogenous, and
                // simulcast is a lot of work for the robot without much to gain.
                // We observed that nvenc aggressively enforces the target bitrate,
                // and combined with simulcast results in very low quality video with compression artifacts.
                let video_codec = session.video_codec_override.unwrap_or(DEFAULT_VIDEO_CODEC);
                let video_encoder_backend: VideoEncoderBackend = session.video_encoder.into();
                debug!(
                    "publishing video track for channel {channel_id:?} with codec {video_codec:?} \
                     and preferred encoder backend {video_encoder_backend:?}"
                );
                warn_if_encoder_backend_unavailable(video_encoder_backend, video_codec);
                let publish_options = TrackPublishOptions {
                    video_codec,
                    video_encoder: video_encoder_backend,
                    simulcast: false,
                    ..Default::default()
                };
                match local_participant
                    .publish_track(local_track, publish_options)
                    .await
                {
                    Ok(publication) => {
                        let sid = publication.sid();
                        debug!(
                            "published {video_codec:?} video track {sid} for channel {channel_id:?}"
                        );
                        // Only store the SID if the publisher in state is still the
                        // one we created. A teardown+resubscribe cycle could have
                        // replaced it with a different publisher.
                        let store = {
                            let mut state = session.channel_registry.write();
                            let is_ours = state
                                .get_video_publisher(&channel_id)
                                .is_some_and(|p| Arc::ptr_eq(&p, &expected_publisher));
                            if is_ours {
                                state.insert_video_track_sid(channel_id, sid.clone());
                            }
                            is_ours
                        };
                        if !store {
                            debug!(
                                "video track {sid} for channel {channel_id:?} was torn down during publish; unpublishing"
                            );
                            if let Err(e) = local_participant.unpublish_track(&sid).await {
                                error!("failed to unpublish orphaned video track {sid}: {e:?}");
                            }
                        }
                    }
                    Err(e) => {
                        error!(
                            "failed to publish {video_codec:?} video track for channel {channel_id:?}: {e:?}"
                        );
                    }
                }
            });
        }
    }

    /// Stop video tracks for last-unsubscribed channels.
    ///
    /// Caller must hold `subscription_lock`.
    fn stop_video_tracks(self: &Arc<Self>, last_unsubscribed: &[ChannelId]) {
        for &channel_id in last_unsubscribed {
            self.teardown_video_track(channel_id);
        }
    }

    /// Creates point-cloud transcoding publishers for compression-enabled channels gaining
    /// their first data subscriber.
    ///
    /// Publishers own a background task that Draco-encodes every logged cloud, so they
    /// exist only while the channel has subscribers; see
    /// [`Self::stop_point_cloud_publishers`]. Channels without compression enabled are
    /// skipped.
    ///
    /// Caller must hold `subscription_lock`.
    fn start_point_cloud_publishers(self: &Arc<Self>, first_subscribed: &[ChannelId]) {
        if first_subscribed.is_empty() {
            return;
        }
        let mut state = self.channel_registry.write();
        for &channel_id in first_subscribed {
            // The compression state carries the topic and resolved config, so no second
            // (fallible) channel lookup is needed here.
            let Some((topic, config)) = state
                .get_point_cloud_compression(&channel_id)
                .map(|compression| (compression.topic.clone(), compression.config))
            else {
                continue;
            };
            state.insert_point_cloud_publisher(
                channel_id,
                Arc::new(PointCloudPublisher::new(
                    &self.runtime,
                    self.weak_self.clone(),
                    channel_id,
                    topic,
                    config,
                )),
            );
        }
    }

    /// Drops the point-cloud transcoding publishers for channels losing their last data
    /// subscriber, terminating their background transcoding tasks. The compression
    /// configuration (and the advertised `foxglove.CompressedPointCloud` schema) persists
    /// for the lifetime of the channel.
    ///
    /// Any active compression warning is cleared too: unlike an oversized-drop status
    /// (which outlives the channel's subscriptions), a compression warning is
    /// produced by the publisher being torn down here. Keeping it would replay a warning
    /// from a dead publisher generation to the next subscriber before the fresh publisher
    /// has encoded anything — and leave a resolved failure showing until the sweeper's
    /// quiet period elapses. If the cloud still can't be compressed, the fresh publisher
    /// re-warns on its first failure (the throttle entry is gone too).
    ///
    /// Called on both explicit unsubscribe and participant disconnect, so it is the common
    /// point tying the warning's lifetime to the publisher's.
    ///
    /// Caller must hold `subscription_lock`.
    fn stop_point_cloud_publishers(&self, last_unsubscribed: &[ChannelId]) {
        if last_unsubscribed.is_empty() {
            return;
        }
        {
            let mut state = self.channel_registry.write();
            for &channel_id in last_unsubscribed {
                state.remove_point_cloud_publisher(&channel_id);
            }
        }
        // Drop each torn-down channel's warning, then retract it (broadcast reaches the
        // last subscriber, who just left; other participants no-op). Collect under the
        // lock and broadcast after releasing it.
        let cleared: SmallVec<[ChannelId; 4]> = {
            let mut warnings = self.active_compression_warnings.lock();
            last_unsubscribed
                .iter()
                .copied()
                .filter(|id| warnings.remove(id).is_some())
                .collect()
        };
        if !cleared.is_empty() {
            let remove = RemoveStatus::new(cleared.iter().map(|id| compression_status_id(*id)));
            self.broadcast_control(encode_json_message(&remove));
        }
    }

    /// Clean up video runtime state for a single channel: remove publisher, remove and unpublish
    /// track. Does not remove the video schema or metadata, which persist for the lifetime of
    /// the channel.
    ///
    /// Caller must hold `subscription_lock`.
    fn teardown_video_track(&self, channel_id: ChannelId) {
        let sid = {
            let mut state = self.channel_registry.write();
            // Removing the publisher drops it, which closes the mpsc channel and
            // terminates the background processing task.
            state.remove_video_publisher(&channel_id);
            state.remove_video_track_sid(&channel_id)
        };

        if let Some(sid) = sid {
            let local_participant = self.room.local_participant().clone();
            tokio::spawn(async move {
                if let Err(e) = local_participant.unpublish_track(&sid).await {
                    error!("failed to unpublish video track {sid}: {e:?}");
                } else {
                    debug!("unpublished video track {sid} for channel {channel_id:?}");
                }
            });
        }
    }

    /// Publishes data tracks for lossy channels that gained their first data subscriber.
    /// Channels beyond the limit wait for a free slot, with a warning to their data
    /// subscribers.
    ///
    /// Caller must hold `subscription_lock`.
    fn start_data_tracks(&self, first_subscribed: &[ChannelId]) {
        for &channel_id in first_subscribed {
            let acquired = self.data_track_slots.lock().try_acquire(channel_id);
            if acquired {
                self.publish_data_track(channel_id);
                continue;
            }
            let Some(status) = self.data_track_limit_status(channel_id) else {
                continue;
            };
            warn!("{}", status.message);
            let encoded = encode_json_message(&status);
            let sids = self
                .channel_registry
                .read()
                .data_subscriber_sids(&channel_id);
            for participant in self.participant_registry.resolve_sids(sids) {
                participant.send_control(encoded.clone());
            }
        }
    }

    /// Unpublishes the data tracks of lossy channels that lost their last data subscriber, or
    /// stops them waiting for a slot.
    ///
    /// Caller must hold `subscription_lock`.
    fn stop_data_tracks(&self, last_unsubscribed: &[ChannelId]) {
        for &channel_id in last_unsubscribed {
            let was_waiting = self.data_track_slots.lock().remove_waiting(channel_id);
            if was_waiting {
                self.clear_data_track_limit_status(channel_id);
            } else {
                self.teardown_data_track(channel_id);
            }
        }
    }

    /// Spawns the publish of a channel's data track, which holds a data track slot.
    ///
    /// Caller must hold `subscription_lock`.
    fn publish_data_track(&self, channel_id: ChannelId) {
        let data_track = DataTrack::publish(
            &self.runtime,
            self.room.local_participant(),
            channel_id,
            self.cancellation_token.clone(),
            self.max_data_track_message_size,
        );
        self.channel_registry
            .write()
            .insert_data_track(channel_id, data_track);
    }

    /// Unpublishes a channel's data track in the background, then frees its slot.
    ///
    /// Caller must hold `subscription_lock`.
    fn teardown_data_track(&self, channel_id: ChannelId) {
        let Some(mut data_track) = self.channel_registry.write().remove_data_track(&channel_id)
        else {
            return;
        };
        let session = self.weak_self.clone();
        self.runtime.spawn(async move {
            data_track.close().await;
            if let Some(session) = session.upgrade() {
                session.release_data_track_slot();
            }
        });
    }

    /// Frees a data track slot. If a channel is waiting for one, publishes its data track.
    fn release_data_track_slot(&self) {
        let _guard = self.subscription_lock.lock();
        let next = self.data_track_slots.lock().release();
        if let Some(channel_id) = next {
            self.clear_data_track_limit_status(channel_id);
            self.publish_data_track(channel_id);
        }
    }

    /// Returns the warning for a channel waiting for a data track slot.
    fn data_track_limit_status(&self, channel_id: ChannelId) -> Option<Status> {
        let topic = self
            .channel_registry
            .read()
            .get_channel_descriptor(&channel_id)?
            .topic()
            .to_string();
        let max = self.data_track_slots.lock().max();
        Some(build_data_track_limit_status(channel_id, &topic, max))
    }

    /// Retracts the warning for a channel that is no longer waiting for a data track slot.
    fn clear_data_track_limit_status(&self, channel_id: ChannelId) {
        self.broadcast_control(encode_json_message(&RemoveStatus::new([
            data_track_limit_status_id(channel_id),
        ])));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::protocol::v2::server::FetchAssetResponse;
    use crate::remote_common::fetch_asset::{
        AssetHandler, AsyncAssetHandlerFn, BlockingAssetHandlerFn,
    };

    #[test]
    fn encoder_backend_unavailable_for_codec_it_cannot_encode() {
        // Software encoders never produce H.265, and always produce VP8.
        assert!(encoder_backend_unavailable(
            VideoEncoderBackend::Software,
            VideoCodec::H265
        ));
        assert!(!encoder_backend_unavailable(
            VideoEncoderBackend::Software,
            VideoCodec::VP8
        ));
        assert!(!encoder_backend_unavailable(
            VideoEncoderBackend::Auto,
            VideoCodec::H265
        ));
    }

    /// Exercises the same wrapping the reader does: `StreamError` boxed into an
    /// `io::Error` by `handle_byte_stream_from_client`, then classified.
    #[test]
    fn test_is_expected_stream_end() {
        let abnormal =
            std::io::Error::other(StreamError::AbnormalEnd("participant left".to_string()));
        assert!(is_expected_stream_end(&abnormal));

        let eof = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
        assert!(is_expected_stream_end(&eof));

        // Other stream errors are still genuine failures worth logging loudly.
        let bad_header = std::io::Error::other(StreamError::InvalidHeader);
        assert!(!is_expected_stream_end(&bad_header));

        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(!is_expected_stream_end(&reset));
    }

    fn make_participant_with_rx(name: &str) -> (Arc<Participant>, flume::Receiver<Bytes>) {
        make_participant_with_schema_table(name, None)
    }

    fn make_participant_with_schema_table(
        name: &str,
        schema_table: Option<SchemaTable>,
    ) -> (Arc<Participant>, flume::Receiver<Bytes>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let identity = ParticipantIdentity(name.to_string());
        let sid = crate::remote_access::participant::test_sid(&format!("{name}-{n}"));
        let (tx, rx) = flume::bounded(16);
        let pending_resets = Arc::new(parking_lot::Mutex::new(HashSet::new()));
        let reset_notify = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let participant = Arc::new(Participant::new(
            identity,
            sid,
            schema_table,
            tx,
            pending_resets,
            reset_notify,
            cancel,
        ));
        (participant, rx)
    }

    fn test_client(participant: &Arc<Participant>) -> AnyClient {
        AnyClient::from_remote_access(Client::with_sender(
            participant.client_id(),
            participant.participant_id().clone(),
            participant,
        ))
    }

    // ---- fetch asset tests ----

    #[test]
    fn asset_responder_sends_ok_response() {
        let (participant, rx) = make_participant_with_rx("alice");
        let guard = participant.fetch_asset_sem().try_acquire().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 42, guard);
        responder.respond_ok(b"hello world");

        let msg = rx.try_recv().unwrap();
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::asset_data(42, &b"hello world"[..]))
        );
    }

    #[test]
    fn asset_responder_sends_error_response() {
        let (participant, rx) = make_participant_with_rx("alice");
        let guard = participant.fetch_asset_sem().try_acquire().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 42, guard);
        responder.respond_err("something went wrong");

        let msg = rx.try_recv().unwrap();
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::error_message(
                42,
                "something went wrong"
            ))
        );
    }

    #[test]
    fn asset_responder_sends_error_on_drop_without_response() {
        let (participant, rx) = make_participant_with_rx("alice");
        let guard = participant.fetch_asset_sem().try_acquire().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 42, guard);
        drop(responder);

        let msg = rx.try_recv().unwrap();
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::error_message(
                42,
                "Internal server error: asset handler failed to send a response"
            ))
        );
    }

    #[test]
    fn fetch_asset_semaphore_limits_concurrent_requests() {
        let (participant, rx) = make_participant_with_rx("alice");
        let mut guards = Vec::new();
        while let Some(guard) = participant.fetch_asset_sem().try_acquire() {
            guards.push(guard);
        }
        assert!(participant.fetch_asset_sem().try_acquire().is_none());

        participant.send_asset_error("Too many concurrent fetch asset requests", 99);

        let msg = rx.try_recv().unwrap();
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::error_message(
                99,
                "Too many concurrent fetch asset requests"
            ))
        );

        guards.pop();
        assert!(participant.fetch_asset_sem().try_acquire().is_some());
    }

    #[test]
    fn asset_responder_releases_semaphore_on_respond() {
        let (participant, _rx) = make_participant_with_rx("alice");
        let mut guards = Vec::new();
        while let Some(guard) = participant.fetch_asset_sem().try_acquire() {
            guards.push(guard);
        }
        let guard = guards.pop().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 1, guard);

        assert!(participant.fetch_asset_sem().try_acquire().is_none());
        responder.respond_ok(b"data");
        assert!(participant.fetch_asset_sem().try_acquire().is_some());
    }

    #[test]
    fn asset_responder_releases_semaphore_on_drop() {
        let (participant, _rx) = make_participant_with_rx("alice");
        let mut guards = Vec::new();
        while let Some(guard) = participant.fetch_asset_sem().try_acquire() {
            guards.push(guard);
        }
        let guard = guards.pop().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 1, guard);

        assert!(participant.fetch_asset_sem().try_acquire().is_none());
        drop(responder);
        assert!(participant.fetch_asset_sem().try_acquire().is_some());
    }

    #[test]
    fn missing_handler_sends_asset_error() {
        let (participant, rx) = make_participant_with_rx("alice");
        participant.send_asset_error("Server does not have a fetch asset handler", 42);

        let msg = rx.try_recv().unwrap();
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::error_message(
                42,
                "Server does not have a fetch asset handler"
            ))
        );
    }

    #[tokio::test]
    async fn blocking_asset_handler_success() {
        let (participant, rx) = make_participant_with_rx("alice");
        let guard = participant.fetch_asset_sem().try_acquire().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 7, guard);

        let handler = BlockingAssetHandlerFn(Arc::new(
            |_client: AnyClient, _uri: String| -> Result<&[u8], &str> { Ok(b"<robot/>") },
        ));
        handler.fetch("package://test/model.urdf".to_string(), responder);

        let msg = tokio::time::timeout(Duration::from_secs(1), rx.recv_async())
            .await
            .expect("timed out waiting for asset response")
            .expect("channel closed");
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::asset_data(7, &b"<robot/>"[..]))
        );
    }

    #[tokio::test]
    async fn blocking_asset_handler_error() {
        let (participant, rx) = make_participant_with_rx("alice");
        let guard = participant.fetch_asset_sem().try_acquire().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 9, guard);

        let handler = BlockingAssetHandlerFn(Arc::new(
            |_client: AnyClient, _uri: String| -> Result<&[u8], &str> { Err("not found") },
        ));
        handler.fetch("package://missing".to_string(), responder);

        let msg = tokio::time::timeout(Duration::from_secs(1), rx.recv_async())
            .await
            .expect("timed out waiting for asset response")
            .expect("channel closed");
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::error_message(9, "not found"))
        );
    }

    #[tokio::test]
    async fn async_asset_handler_success() {
        let (participant, rx) = make_participant_with_rx("alice");
        let guard = participant.fetch_asset_sem().try_acquire().unwrap();
        let responder = AssetResponder::new(test_client(&participant), 8, guard);

        let handler =
            AsyncAssetHandlerFn(Arc::new(|_client: AnyClient, _uri: String| async move {
                Ok::<_, String>(b"PNG data".to_vec())
            }));
        handler.fetch("https://example.com/asset.png".to_string(), responder);

        let msg = tokio::time::timeout(Duration::from_secs(1), rx.recv_async())
            .await
            .expect("timed out waiting for asset response")
            .expect("channel closed");
        assert_eq!(
            msg,
            encode_binary_message(&FetchAssetResponse::asset_data(8, &b"PNG data"[..]))
        );
    }

    // ---- flush-task tests ----

    /// Spawns a participant with a test writer via `Participant::spawn`.
    /// Returns the participant (for sending), the test writer (for inspecting
    /// writes), and the flush-task's `JoinHandle`.
    fn spawn_test_participant(
        session_cancel: &CancellationToken,
    ) -> (
        Arc<Participant>,
        Arc<crate::remote_access::participant::TestByteStreamWriter>,
        tokio::task::JoinHandle<()>,
    ) {
        use crate::remote_access::participant::{
            ParticipantWriter, TestByteStreamWriter, test_sid,
        };

        let writer = Arc::new(TestByteStreamWriter::default());
        let pending_resets = Arc::new(parking_lot::Mutex::new(HashSet::new()));
        let reset_notify = Arc::new(tokio::sync::Notify::new());
        let (participant, handle) = Participant::spawn(
            ParticipantIdentity("test".to_string()),
            test_sid("flush-test"),
            0,
            None,
            ParticipantWriter::Test(writer.clone()),
            DEFAULT_MESSAGE_BACKLOG_SIZE,
            pending_resets,
            reset_notify,
            session_cancel,
        );
        (participant, writer, handle)
    }

    #[tokio::test]
    async fn flush_task_delivers_messages() {
        let cancel = CancellationToken::new();
        let (participant, writer, handle) = spawn_test_participant(&cancel);

        participant.send_control(Bytes::from_static(b"hello"));
        participant.send_control(Bytes::from_static(b"world"));

        // Drop the participant to signal the flush-task to exit.
        drop(participant);
        handle.await.unwrap();

        let writes = writer.writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0], Bytes::from_static(b"hello"));
        assert_eq!(writes[1], Bytes::from_static(b"world"));
    }

    #[tokio::test]
    async fn flush_task_stops_on_sender_drop() {
        let cancel = CancellationToken::new();
        let (participant, _writer, handle) = spawn_test_participant(&cancel);

        // Drop the participant without cancelling — task should exit because recv returns Err.
        drop(participant);

        let result = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(result.is_ok(), "flush-task did not exit after sender drop");
    }

    #[tokio::test]
    async fn flush_task_stops_on_cancellation() {
        let cancel = CancellationToken::new();
        let (_participant, _writer, handle) = spawn_test_participant(&cancel);

        // Cancel without dropping the participant — task should exit via the select! arm.
        cancel.cancel();

        let result = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(result.is_ok(), "flush-task did not exit after cancellation");
    }

    #[tokio::test]
    async fn flush_tasks_are_independent() {
        // Two participants spawned independently. Dropping one and awaiting its
        // flush-task should not affect the other.
        let cancel = CancellationToken::new();
        let (participant_a, writer_a, handle_a) = spawn_test_participant(&cancel);
        let (participant_b, writer_b, handle_b) = spawn_test_participant(&cancel);

        // Send a message to both.
        participant_a.send_control(Bytes::from_static(b"msg_a"));
        participant_b.send_control(Bytes::from_static(b"msg_b"));

        // Drop B's participant so it flushes and exits.
        drop(participant_b);
        let result = tokio::time::timeout(Duration::from_secs(1), handle_b).await;
        assert!(
            result.is_ok(),
            "task B should complete independently of task A"
        );
        assert_eq!(writer_b.writes(), vec![Bytes::from_static(b"msg_b")]);

        // A should also have written (TestByteStreamWriter is instant).
        drop(participant_a);
        let result = tokio::time::timeout(Duration::from_secs(1), handle_a).await;
        assert!(result.is_ok(), "task A should complete after drop");
        assert_eq!(writer_a.writes(), vec![Bytes::from_static(b"msg_a")]);
    }

    #[tokio::test]
    async fn flush_task_write_failure_triggers_pending_reset() {
        use crate::remote_access::participant::{
            ParticipantWriter, TestByteStreamWriter, test_sid,
        };

        let cancel = CancellationToken::new();
        let writer = Arc::new(TestByteStreamWriter::default());
        writer.set_always_fail_writes(true);

        let pending_resets = Arc::new(parking_lot::Mutex::new(HashSet::new()));
        let reset_notify = Arc::new(tokio::sync::Notify::new());
        let sid = test_sid("write-fail");

        let writer_ref = writer.clone();
        let (participant, handle) = Participant::spawn(
            ParticipantIdentity("test-viewer".to_string()),
            sid.clone(),
            0,
            None,
            ParticipantWriter::Test(writer),
            DEFAULT_MESSAGE_BACKLOG_SIZE,
            pending_resets.clone(),
            reset_notify.clone(),
            &cancel,
        );

        participant.send_control(Bytes::from_static(b"trigger failure"));

        // The flush-task should exit after the write error.
        let result = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(
            result.is_ok(),
            "flush-task did not exit after write failure"
        );

        let resets: Vec<_> = pending_resets.lock().drain().collect();
        assert_eq!(
            resets,
            vec![sid],
            "write failure should populate pending_resets"
        );

        // Confirm the flush task actually attempted a write (proving the
        // reset came from the write-failure path, not queue overflow).
        assert_eq!(
            writer_ref.attempted_writes(),
            1,
            "flush task should have attempted exactly one write"
        );
    }

    fn make_test_participant(queue_size: usize) -> (Participant, flume::Receiver<Bytes>) {
        let (tx, rx) = flume::bounded::<Bytes>(queue_size);
        let pending_resets = Arc::new(parking_lot::Mutex::new(HashSet::new()));
        let reset_notify = Arc::new(tokio::sync::Notify::new());
        let cancel = CancellationToken::new();
        let participant = Participant::new(
            ParticipantIdentity("alice".to_string()),
            crate::remote_access::participant::test_sid("alice"),
            None,
            tx,
            pending_resets,
            reset_notify,
            cancel,
        );
        (participant, rx)
    }

    #[test]
    fn try_queue_control_returns_false_when_full() {
        let (participant, _rx) = make_test_participant(1);

        // First message fits.
        assert!(participant.try_queue_control(Bytes::from_static(b"first")));
        // Second message overflows the 1-slot queue.
        assert!(!participant.try_queue_control(Bytes::from_static(b"second")));
    }

    #[test]
    fn try_queue_control_returns_true_when_disconnected() {
        let (participant, rx) = make_test_participant(1);

        // Drop the receiver — channel disconnected.
        drop(rx);
        // Disconnected returns true (no reset needed).
        assert!(participant.try_queue_control(Bytes::from_static(b"msg")));
    }

    // ---- parameter handler responder tests ----

    use crate::protocol::common::parameter::Parameter as CommonParameter;
    use crate::protocol::common::server::ParameterValues;
    use crate::protocol::common::server::status::{Level as StatusLevel, Status};
    use crate::remote_common::parameters::{GetParametersResponder, SetParametersResponder};

    /// Decode the next control message — which is framed as 1 byte opcode + 4 byte LE length +
    /// JSON payload — as a `T`.
    fn recv_json<T: serde::de::DeserializeOwned>(rx: &flume::Receiver<Bytes>) -> T {
        let bytes = rx.try_recv().expect("expected control message");
        assert!(
            bytes.len() >= 5,
            "control msg too short: {} bytes",
            bytes.len()
        );
        assert_eq!(bytes[0], 1, "expected JSON opcode (1), got {}", bytes[0]);
        let len = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
        let payload = &bytes[5..5 + len];
        serde_json::from_slice(payload).expect("failed to decode control msg payload")
    }

    // ---- channel advertisement tests ----

    use crate::protocol::common::schema::Schema as ProtocolSchema;
    use crate::protocol::v2::server::{Advertise, AdvertiseWithSchemaTable};

    /// Decode a framed JSON control message (see [`recv_json`]) as an inline advertisement.
    fn recv_advertise(rx: &flume::Receiver<Bytes>) -> Advertise<'static> {
        let bytes = rx.try_recv().expect("expected control message");
        decode_advertise(&bytes)
    }

    fn decode_advertise(bytes: &Bytes) -> Advertise<'static> {
        let (opcode, payload) = split_json_frame(bytes);
        assert_eq!(opcode, 1, "expected JSON opcode (1), got {opcode}");
        serde_json::from_slice::<Advertise>(payload)
            .expect("failed to decode advertise")
            .into_owned()
    }

    /// Decode a framed JSON control message (see [`recv_json`]) as a deduplicated advertisement.
    fn recv_advertise_schema_table(
        rx: &flume::Receiver<Bytes>,
    ) -> AdvertiseWithSchemaTable<'static> {
        let bytes = rx.try_recv().expect("expected control message");
        let (opcode, payload) = split_json_frame(&bytes);
        assert_eq!(opcode, 1, "expected JSON opcode (1), got {opcode}");
        serde_json::from_slice::<AdvertiseWithSchemaTable>(payload)
            .expect("failed to decode advertise")
            .into_owned()
    }

    fn split_json_frame(bytes: &[u8]) -> (u8, &[u8]) {
        let len = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
        (bytes[0], &bytes[5..5 + len])
    }

    fn inline_advertisement(
        channels: &[(u64, &'static str, Option<Schema>)],
    ) -> Advertise<'static> {
        Advertise::new(channels.iter().map(|(id, topic, schema)| {
            let mut builder = advertise::Channel::builder(*id, *topic, "json");
            if let Some(schema) = schema {
                builder = builder.with_schema(ProtocolSchema::new(
                    schema.name.clone(),
                    schema.encoding.clone(),
                    schema.data.clone(),
                ));
            }
            builder.build().unwrap()
        }))
    }

    #[test]
    fn send_advertisement_inlines_schemas_without_schema_table() {
        let (participant, rx) = make_participant_with_rx("alice");
        let schema = Schema::new("A", "jsonschema", b"{}");
        let advertise = inline_advertisement(&[(1, "/a", Some(schema))]);

        let inline_encoded = OnceCell::new();
        participant.send_advertisement(&advertise, &inline_encoded);

        // The pre-encoded inline form is what gets queued, byte for byte.
        let msg = rx.try_recv().unwrap();
        assert_eq!(msg, encode_json_message(&advertise));
        assert_eq!(inline_encoded.get(), Some(&msg));
        let parsed = decode_advertise(&msg);
        assert_eq!(parsed.channels[0].schema_name, "A");
        assert_eq!(parsed.channels[0].schema, "{}");
    }

    #[test]
    fn send_advertisement_deduplicates_schemas_per_participant() {
        let (alice, alice_rx) =
            make_participant_with_schema_table("alice", Some(SchemaTable::default()));
        let (bob, bob_rx) = make_participant_with_schema_table("bob", Some(SchemaTable::default()));
        let (carol, carol_rx) = make_participant_with_rx("carol");
        let schema_a = Schema::new("A", "jsonschema", b"{}");
        let schema_b = Schema::new("B", "jsonschema", b"{}");

        // First broadcast: Alice receives the schema table; Carol receives inline schemas.
        let first = inline_advertisement(&[
            (1, "/a1", Some(schema_a.clone())),
            (2, "/a2", Some(schema_a.clone())),
            (3, "/none", None),
        ]);
        let inline_encoded = OnceCell::new();
        for participant in [&alice, &carol] {
            participant.send_advertisement(&first, &inline_encoded);
        }
        let msg = recv_advertise_schema_table(&alice_rx);
        assert_eq!(msg.schemas.len(), 1);
        assert_eq!(msg.schemas[0].id, 1);
        assert_eq!(msg.schemas[0].name, "A");
        let ids: Vec<_> = msg.channels.iter().map(|c| c.schema_id).collect();
        assert_eq!(ids, [Some(1), Some(1), None]);
        let msg = recv_advertise(&carol_rx);
        assert_eq!(msg.channels[0].schema_name, "A");

        // Second broadcast: Alice only receives the new schema; Bob, who joined later with his
        // own table, receives both schemas with IDs allocated from 1 on his connection.
        let second = inline_advertisement(&[
            (4, "/a3", Some(schema_a.clone())),
            (5, "/b", Some(schema_b.clone())),
        ]);
        let inline_encoded = OnceCell::new();
        for participant in [&alice, &bob] {
            participant.send_advertisement(&second, &inline_encoded);
        }
        let msg = recv_advertise_schema_table(&alice_rx);
        assert_eq!(msg.schemas.len(), 1);
        assert_eq!(msg.schemas[0].id, 2);
        assert_eq!(msg.schemas[0].name, "B");
        let ids: Vec<_> = msg.channels.iter().map(|c| c.schema_id).collect();
        assert_eq!(ids, [Some(1), Some(2)]);

        let msg = recv_advertise_schema_table(&bob_rx);
        let mut names: Vec<_> = msg
            .schemas
            .iter()
            .map(|s| (s.id, s.name.as_ref()))
            .collect();
        names.sort();
        assert_eq!(names, [(1, "A"), (2, "B")]);
        let ids: Vec<_> = msg.channels.iter().map(|c| c.schema_id).collect();
        assert_eq!(ids, [Some(1), Some(2)]);

        // No inline encoding was needed for this broadcast.
        assert!(inline_encoded.get().is_none());
        assert!(carol_rx.try_recv().is_err());
    }

    #[test]
    fn get_parameters_responder_sends_values() {
        let (participant, rx) = make_participant_with_rx("alice");
        let client = test_client(&participant);
        let guard = participant.parameter_sem().try_acquire().unwrap();
        let responder = GetParametersResponder::new(client, Some("req-1".to_string()), guard);

        responder.respond(vec![CommonParameter::float64("foo", 1.0)]);

        let msg: ParameterValues = recv_json(&rx);
        assert_eq!(msg.id.as_deref(), Some("req-1"));
        assert_eq!(msg.parameters, vec![CommonParameter::float64("foo", 1.0)]);
    }

    #[test]
    fn get_parameters_responder_drop_sends_error() {
        let (participant, rx) = make_participant_with_rx("alice");
        let client = test_client(&participant);
        let guard = participant.parameter_sem().try_acquire().unwrap();
        let responder = GetParametersResponder::new(client, Some("req-1".to_string()), guard);

        drop(responder);

        let status: Status = recv_json(&rx);
        assert_eq!(status.level, StatusLevel::Error);
        assert!(status.message.contains("failed to send a response"));
    }

    #[test]
    fn set_parameters_responder_echoes_when_request_id_set() {
        let (participant, rx) = make_participant_with_rx("alice");
        let client = test_client(&participant);
        let guard = participant.parameter_sem().try_acquire().unwrap();
        let responder = SetParametersResponder::new(client, Some("set-1".to_string()), guard);

        responder.respond(vec![CommonParameter::float64("foo", 2.0)]);

        let msg: ParameterValues = recv_json(&rx);
        assert_eq!(msg.id.as_deref(), Some("set-1"));
        assert_eq!(msg.parameters, vec![CommonParameter::float64("foo", 2.0)]);
    }

    #[test]
    fn set_parameters_responder_no_echo_without_request_id() {
        let (participant, rx) = make_participant_with_rx("alice");
        let client = test_client(&participant);
        let guard = participant.parameter_sem().try_acquire().unwrap();
        let responder = SetParametersResponder::new(client, None, guard);

        responder.respond(vec![CommonParameter::float64("foo", 2.0)]);

        // No echo without a request_id.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn set_parameters_responder_drop_sends_error() {
        let (participant, rx) = make_participant_with_rx("alice");
        let client = test_client(&participant);
        let guard = participant.parameter_sem().try_acquire().unwrap();
        let responder = SetParametersResponder::new(client, Some("set-1".to_string()), guard);

        drop(responder);

        let status: Status = recv_json(&rx);
        assert_eq!(status.level, StatusLevel::Error);
        assert!(status.message.contains("failed to send a response"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn build_drop_status_has_warning_level_stable_id_and_message() {
        let channel_id = ChannelId::new(7);
        let report = OversizedDropReport {
            dropped_since_last: 3,
            size_limit: 100 * 1024,
        };
        let status = build_drop_status(channel_id, "/points", report);

        assert_eq!(status.level, StatusLevel::Warning);
        assert_eq!(status.id.as_deref(), Some("channel-drops-7"));
        assert_eq!(
            status.message,
            "Dropped 3 messages on topic /points: exceeds 100 KiB per-message size limit"
        );
    }

    #[test]
    fn build_drop_status_uses_singular_for_one_dropped_message() {
        let report = OversizedDropReport {
            dropped_since_last: 1,
            size_limit: 1200,
        };
        let status = build_drop_status(ChannelId::new(1), "/points", report);
        assert_eq!(
            status.message,
            "Dropped 1 message on topic /points: exceeds 1.17 KiB per-message size limit"
        );
    }

    #[test]
    fn format_byte_size_renders_human_readable_units() {
        assert_eq!(format_byte_size(512), "512 bytes");
        assert_eq!(format_byte_size(1200), "1.17 KiB");
        assert_eq!(format_byte_size(1536), "1.5 KiB");
        assert_eq!(format_byte_size(100 * 1024), "100 KiB");
        assert_eq!(format_byte_size(2 * 1024 * 1024), "2 MiB");
    }

    fn active_drop_status(last_report: std::time::Instant) -> ActiveDropStatus {
        ActiveDropStatus {
            last_report,
            report: OversizedDropReport {
                dropped_since_last: 1,
                size_limit: 1200,
            },
        }
    }

    #[test]
    fn drain_expired_drop_statuses_removes_only_stale_entries() {
        let quiet = Duration::from_secs(60);
        let now = std::time::Instant::now();

        let stale = ChannelId::new(1);
        let fresh = ChannelId::new(2);
        let mut statuses = HashMap::from([
            // Idle exactly the quiet period → expired (boundary is inclusive).
            (stale, active_drop_status(now - quiet)),
            // Idle less than the quiet period → retained.
            (fresh, active_drop_status(now - Duration::from_secs(30))),
        ]);

        let expired = drain_expired_warnings(&mut statuses, now, quiet, |s| s.last_report);

        assert_eq!(expired, vec![stale]);
        assert!(
            !statuses.contains_key(&stale),
            "stale entry should be drained"
        );
        assert!(
            statuses.contains_key(&fresh),
            "fresh entry should be left alone"
        );
    }

    #[test]
    fn drain_expired_drop_statuses_noop_when_all_fresh() {
        let quiet = Duration::from_secs(60);
        let now = std::time::Instant::now();
        let fresh = ChannelId::new(9);
        let mut statuses = HashMap::from([(fresh, active_drop_status(now))]);

        let expired = drain_expired_warnings(&mut statuses, now, quiet, |s| s.last_report);

        assert!(expired.is_empty());
        assert_eq!(statuses.len(), 1);
    }
}
