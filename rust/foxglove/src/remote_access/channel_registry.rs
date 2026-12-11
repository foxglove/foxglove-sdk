use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use livekit::id::{ParticipantSid, TrackSid};
use smallvec::SmallVec;
use tracing::{debug, info};

use crate::protocol::v2::server::advertise;

use crate::remote_access::qos::{QosProfile, Reliability};
use crate::remote_access::session::PointCloudPublisher;
use crate::remote_access::session::{DataTrack, VideoInputSchema, VideoMetadata, VideoPublisher};
use crate::{ChannelDescriptor, ChannelId, RawChannel};

/// Channels that lost their last subscriber when a participant was removed.
pub(super) struct RemovedSubscriptions {
    /// Channel IDs that lost their last subscriber (of any type).
    pub(super) last_unsubscribed: SmallVec<[ChannelId; 4]>,
    /// Channel IDs that lost their last video subscriber.
    pub(super) last_video_unsubscribed: SmallVec<[ChannelId; 4]>,
    /// Lossy channel IDs that lost their last data subscriber.
    pub(super) last_data_unsubscribed: SmallVec<[ChannelId; 4]>,
    /// Descriptors for all channels the participant was subscribed to at removal time.
    pub(super) subscribed_descriptors: SmallVec<[ChannelDescriptor; 4]>,
    /// Client channels that were advertised by the removed participant.
    pub(super) client_channels: Vec<ChannelDescriptor>,
}

/// Result of subscribing a participant to channels.
pub(super) struct SubscribeResult {
    /// Channel IDs that gained their first subscriber.
    pub(super) first_subscribed: SmallVec<[ChannelId; 4]>,
    /// Descriptors for all channels where this participant was actually added.
    pub(super) newly_subscribed_descriptors: SmallVec<[ChannelDescriptor; 4]>,
}

/// Result of unsubscribing a participant from channels.
pub(super) struct UnsubscribeResult {
    /// Channel IDs that lost their last subscriber.
    pub(super) last_unsubscribed: SmallVec<[ChannelId; 4]>,
    /// Descriptors for all channels where this participant was actually removed.
    pub(super) actually_unsubscribed_descriptors: SmallVec<[ChannelDescriptor; 4]>,
}

/// Lossy channels whose data subscribers changed, as reported by
/// [`ChannelRegistry::update_data_subscribers`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct DataSubscriberChanges {
    /// Lossy channel IDs that gained their first data subscriber.
    pub(super) first_subscribed: SmallVec<[ChannelId; 4]>,
    /// Lossy channel IDs that lost their last data subscriber.
    pub(super) last_unsubscribed: SmallVec<[ChannelId; 4]>,
}

/// Compression state for a point-cloud channel: the channel's topic plus the resolved
/// [`PointCloudCompressionConfig`](crate::remote_access::point_cloud_compression::PointCloudCompressionConfig)
/// (input schema to decode + Draco settings to encode with).
///
/// The topic and input schema are captured at advertise time so that publisher creation
/// needs no second, fallible channel lookup: a silent miss there would deliver raw clouds
/// on a channel advertised as `foxglove.CompressedPointCloud`. The compression *warning*
/// is owned by the session ([`RemoteAccessSession::report_compression_failure`]), keyed
/// per channel, not stored here.
pub(super) struct PointCloudCompressionState {
    /// The channel's topic, used to name the channel in viewer-facing warnings.
    pub(super) topic: String,
    /// The input format to decode and the Draco settings to encode with.
    pub(super) config: crate::remote_access::point_cloud_compression::PointCloudCompressionConfig,
}

/// Channel registry and per-channel derived state for a remote access session.
///
/// Holds advertised channels, their QoS, subscriptions (data + video), publisher and track
/// state, and the inverse-indexed channels participants have advertised to us. Participant
/// membership lives on [`super::participant_registry::ParticipantRegistry`]; parameter
/// subscriptions live on [`super::parameter_subscriptions::ParameterSubscriptions`].
///
/// Contains no locking; callers are responsible for synchronization.
///
/// Subscriptions are tracked in two maps:
/// - `subscriptions`: all subscribers regardless of type, for Context first/last notifications.
/// - `video_subscribers`: video subscribers, for managing video track lifecycle.
///
/// A subscriber is a "data subscriber" if they appear in `subscriptions` but not in
/// `video_subscribers`. See [`Self::has_data_subscribers`].
///
/// All per-participant maps (`subscriptions`, `video_subscribers`,
/// `client_channels`) are keyed by [`ParticipantSid`] rather than identity, so
/// a same-identity reconnect cannot inherit the prior connection's state: each
/// connection instance gets a fresh SID, and a stale snapshotted SID resolves
/// to `None` in the participant registry rather than the new instance.
pub(super) struct ChannelRegistry {
    /// Channels that have been advertised to participants.
    channels: HashMap<ChannelId, Arc<RawChannel>>,
    /// QoS profile per channel.
    qos_profiles: HashMap<ChannelId, QosProfile>,
    /// All subscriber SIDs per channel, regardless of subscription type.
    subscriptions: HashMap<ChannelId, SmallVec<[ParticipantSid; 1]>>,
    /// Data tracks, keyed by channel ID.
    data_tracks: HashMap<ChannelId, DataTrack>,
    /// Lossy channels with data subscribers, as of the last
    /// [`Self::update_data_subscribers`].
    data_subscribed: HashSet<ChannelId>,
    /// Video subscriber SIDs per channel.
    video_subscribers: HashMap<ChannelId, SmallVec<[ParticipantSid; 1]>>,
    /// Detected video input schemas for channels.
    video_schemas: HashMap<ChannelId, VideoInputSchema>,
    /// Active video publishers, keyed by channel ID.
    video_publishers: HashMap<ChannelId, Arc<VideoPublisher>>,
    /// Track SIDs for published video tracks.
    video_track_sids: HashMap<ChannelId, TrackSid>,
    /// Video metadata last advertised for each video channel.
    video_metadata: HashMap<ChannelId, VideoMetadata>,
    /// Compression state for point-cloud channels, keyed by channel ID. Channels
    /// present here are advertised with the `foxglove.CompressedPointCloud` schema for
    /// the lifetime of the channel; a publisher exists in `point_cloud_publishers` only
    /// while the channel has data subscribers.
    point_cloud_compression: HashMap<ChannelId, PointCloudCompressionState>,
    /// Active point-cloud transcoding publishers, keyed by channel ID. Channels present
    /// here have their messages diverted to the publisher's background transcoding task.
    /// Publishers are created when a compression-enabled channel gains its first data
    /// subscriber and dropped when it loses its last, so transcoding only runs while
    /// someone is receiving the output.
    point_cloud_publishers: HashMap<ChannelId, Arc<PointCloudPublisher>>,
    /// Client-advertised channels, keyed by participant SID then client-assigned channel ID.
    client_channels: HashMap<ParticipantSid, HashMap<ChannelId, ChannelDescriptor>>,
}

impl ChannelRegistry {
    pub fn new() -> Self {
        Self {
            channels: HashMap::new(),
            qos_profiles: HashMap::new(),
            subscriptions: HashMap::new(),
            data_tracks: HashMap::new(),
            data_subscribed: HashSet::new(),
            video_subscribers: HashMap::new(),
            video_schemas: HashMap::new(),
            video_publishers: HashMap::new(),
            video_track_sids: HashMap::new(),
            video_metadata: HashMap::new(),
            point_cloud_compression: HashMap::new(),
            point_cloud_publishers: HashMap::new(),
            client_channels: HashMap::new(),
        }
    }

    /// Sweeps `sid` out of every channel-subscription map and removes the
    /// participant's client-channel set, returning the descriptors of channels
    /// that lost their last subscriber (and other aftercare info) for the
    /// caller to fire listener callbacks on.
    ///
    /// Does not touch the participant registry — the caller is expected to
    /// have already removed the participant entry there. No-op if `sid` has
    /// no subscriptions or client channels.
    #[must_use]
    pub fn cleanup_for_removed_participant(
        &mut self,
        sid: &ParticipantSid,
    ) -> RemovedSubscriptions {
        info!("cleaning up state for removed participant sid={sid:?}");

        let mut subscribed: SmallVec<[ChannelId; 4]> = SmallVec::new();
        let mut last_unsubscribed: SmallVec<[ChannelId; 4]> = SmallVec::new();
        let mut subscribed_descriptors: SmallVec<[ChannelDescriptor; 4]> = SmallVec::new();
        for (&channel_id, subscribers) in &mut self.subscriptions {
            if let Some(pos) = subscribers.iter().position(|s| s == sid) {
                subscribers.swap_remove(pos);
                subscribed.push(channel_id);
                debug_assert!(
                    self.channels.contains_key(&channel_id),
                    "Channel {channel_id:?} has subscribers but is not advertised"
                );
                if let Some(descriptor) = self.channels.get(&channel_id).map(|ch| ch.descriptor()) {
                    subscribed_descriptors.push(descriptor.clone());
                }
                if subscribers.is_empty() {
                    last_unsubscribed.push(channel_id);
                }
            }
        }

        let mut last_video_unsubscribed: SmallVec<[ChannelId; 4]> = SmallVec::new();
        self.video_subscribers.retain(|&channel_id, subscribers| {
            subscribers.retain(|s| s != sid);
            if subscribers.is_empty() {
                last_video_unsubscribed.push(channel_id);
                false
            } else {
                true
            }
        });

        let data_changes = self.update_data_subscribers(&subscribed);

        let client_channels = self
            .client_channels
            .remove(sid)
            .map(|map| map.into_values().collect())
            .unwrap_or_default();

        RemovedSubscriptions {
            last_unsubscribed,
            last_video_unsubscribed,
            last_data_unsubscribed: data_changes.last_unsubscribed,
            subscribed_descriptors,
            client_channels,
        }
    }

    /// Records a client-advertised channel for a participant.
    ///
    /// Returns `true` if the channel was inserted, or `false` if the participant already
    /// had a channel with the same ID advertised.
    pub fn insert_client_channel(
        &mut self,
        sid: &ParticipantSid,
        channel: ChannelDescriptor,
    ) -> bool {
        let map = self.client_channels.entry(sid.clone()).or_default();
        match map.entry(channel.id()) {
            Entry::Occupied(_) => false,
            Entry::Vacant(v) => {
                v.insert(channel);
                true
            }
        }
    }

    /// Returns a client-advertised channel for a participant, if present.
    pub fn get_client_channel(
        &self,
        sid: &ParticipantSid,
        channel_id: ChannelId,
    ) -> Option<&ChannelDescriptor> {
        self.client_channels.get(sid)?.get(&channel_id)
    }

    /// Removes and returns a client-advertised channel for a participant.
    pub fn remove_client_channel(
        &mut self,
        sid: &ParticipantSid,
        channel_id: ChannelId,
    ) -> Option<ChannelDescriptor> {
        let map = self.client_channels.get_mut(sid)?;
        let descriptor = map.remove(&channel_id)?;
        if map.is_empty() {
            self.client_channels.remove(sid);
        }
        Some(descriptor)
    }

    /// Returns the descriptor for an advertised server channel.
    pub fn get_channel_descriptor(&self, channel_id: &ChannelId) -> Option<&ChannelDescriptor> {
        self.channels.get(channel_id).map(|ch| ch.descriptor())
    }

    /// Returns all subscriber SIDs for the given channel.
    pub fn channel_subscriber_sids(&self, channel_id: &ChannelId) -> SmallVec<[ParticipantSid; 4]> {
        self.subscriptions
            .get(channel_id)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Records a channel as advertised.
    pub fn insert_channel(&mut self, channel: &Arc<RawChannel>) {
        self.channels.insert(channel.id(), channel.clone());
    }

    /// Records the QoS profile for a channel.
    pub fn insert_qos_profile(&mut self, channel_id: ChannelId, qos: QosProfile) {
        self.qos_profiles.insert(channel_id, qos);
    }

    /// Returns the QoS profile for a channel, defaulting to [`QosProfile::default()`].
    pub fn qos_profile(&self, channel_id: &ChannelId) -> QosProfile {
        self.qos_profiles
            .get(channel_id)
            .copied()
            .unwrap_or_default()
    }

    /// Returns SIDs of participants that have data subscriptions for a channel.
    ///
    /// A "data subscriber" is one in `subscriptions` but not `video_subscribers`.
    pub fn data_subscriber_sids(&self, channel_id: &ChannelId) -> SmallVec<[ParticipantSid; 4]> {
        let Some(subscribers) = self.subscriptions.get(channel_id) else {
            return SmallVec::new();
        };
        let video_subs = self.video_subscribers.get(channel_id);
        subscribers
            .iter()
            .filter(|sid| !video_subs.is_some_and(|vs| vs.contains(sid)))
            .cloned()
            .collect()
    }

    /// Returns `true` if the channel is currently advertised.
    pub fn has_channel(&self, channel_id: &ChannelId) -> bool {
        self.channels.contains_key(channel_id)
    }

    /// Removes an advertised channel. Returns `true` if it was present.
    ///
    /// Does not remove the channel's data track; the caller is responsible for unpublishing it.
    pub fn remove_channel(&mut self, channel_id: ChannelId) -> bool {
        self.subscriptions.remove(&channel_id);
        self.data_subscribed.remove(&channel_id);
        self.qos_profiles.remove(&channel_id);
        self.video_subscribers.remove(&channel_id);
        self.video_metadata.remove(&channel_id);
        self.point_cloud_compression.remove(&channel_id);
        self.point_cloud_publishers.remove(&channel_id);
        self.channels.remove(&channel_id).is_some()
    }

    /// Calls `f` with a reference to the advertised channels map.
    ///
    /// Returns `None` if the channels map is empty; otherwise returns `Some(f(&channels))`.
    pub fn with_channels<R>(
        &self,
        f: impl FnOnce(&HashMap<ChannelId, Arc<RawChannel>>) -> R,
    ) -> Option<R> {
        if self.channels.is_empty() {
            return None;
        }
        Some(f(&self.channels))
    }

    /// Records a video input schema for a channel.
    pub fn insert_video_schema(&mut self, channel_id: ChannelId, schema: VideoInputSchema) {
        self.video_schemas.insert(channel_id, schema);
    }

    /// Returns the video input schema for a channel, if any.
    pub fn get_video_schema(&self, channel_id: &ChannelId) -> Option<VideoInputSchema> {
        self.video_schemas.get(channel_id).copied()
    }

    /// Removes the video input schema and associated video metadata for a channel.
    pub fn remove_video_schema(&mut self, channel_id: &ChannelId) {
        self.video_schemas.remove(channel_id);
        self.video_metadata.remove(channel_id);
    }

    /// Inserts a video publisher for a channel.
    pub fn insert_video_publisher(
        &mut self,
        channel_id: ChannelId,
        publisher: Arc<VideoPublisher>,
    ) {
        self.video_publishers.insert(channel_id, publisher);
    }

    /// Returns the video publisher for a channel, if any.
    pub fn get_video_publisher(&self, channel_id: &ChannelId) -> Option<Arc<VideoPublisher>> {
        self.video_publishers.get(channel_id).cloned()
    }

    /// Removes the video publisher for a channel.
    pub fn remove_video_publisher(&mut self, channel_id: &ChannelId) {
        self.video_publishers.remove(channel_id);
    }

    /// Inserts a track SID for a published video track.
    pub fn insert_video_track_sid(&mut self, channel_id: ChannelId, sid: TrackSid) {
        self.video_track_sids.insert(channel_id, sid);
    }

    /// Removes and returns the track SID for a channel, if any.
    pub fn remove_video_track_sid(&mut self, channel_id: &ChannelId) -> Option<TrackSid> {
        self.video_track_sids.remove(channel_id)
    }

    /// Returns an iterator over video publishers keyed by channel ID.
    pub fn iter_video_publishers(
        &self,
    ) -> impl Iterator<Item = (&ChannelId, &Arc<VideoPublisher>)> {
        self.video_publishers.iter()
    }

    /// Stores video metadata for a video channel.
    pub fn insert_video_metadata(&mut self, channel_id: ChannelId, metadata: VideoMetadata) {
        self.video_metadata.insert(channel_id, metadata);
    }

    /// Removes video metadata for a video channel.
    #[cfg(test)]
    fn remove_video_metadata(&mut self, channel_id: &ChannelId) {
        self.video_metadata.remove(channel_id);
    }

    /// Annotates channels in an advertise message with video metadata for channels that have a
    /// detected video schema.
    pub fn add_metadata_to_advertisement(&self, advertise: &mut advertise::Advertise<'_>) {
        for ch in &mut advertise.channels {
            let channel_id = ChannelId::new(ch.id);
            if self.qos_profile(&channel_id).reliability == Reliability::Reliable {
                ch.metadata
                    .insert("foxglove.reliable".to_string(), "true".to_string());
            }
            if self.video_schemas.contains_key(&channel_id) {
                ch.metadata
                    .insert("foxglove.hasVideoTrack".to_string(), "true".to_string());
            }
            if let Some(meta) = self.video_metadata.get(&channel_id) {
                ch.metadata.insert(
                    "foxglove.videoSourceEncoding".to_string(),
                    meta.encoding.as_str().to_string(),
                );
                if !meta.frame_id.is_empty() {
                    ch.metadata
                        .insert("foxglove.videoFrameId".to_string(), meta.frame_id.clone());
                }
            }
        }
    }

    /// Enables point-cloud compression for a channel with the given state.
    ///
    /// The channel is advertised with the `foxglove.CompressedPointCloud` schema; a
    /// transcoding publisher is created separately once the channel has data subscribers.
    pub fn insert_point_cloud_compression(
        &mut self,
        channel_id: ChannelId,
        state: PointCloudCompressionState,
    ) {
        self.point_cloud_compression.insert(channel_id, state);
    }

    /// Returns the compression state for a channel, if point-cloud compression is
    /// enabled for it.
    pub fn get_point_cloud_compression(
        &self,
        channel_id: &ChannelId,
    ) -> Option<&PointCloudCompressionState> {
        self.point_cloud_compression.get(channel_id)
    }

    /// Inserts a point-cloud transcoding publisher for a channel.
    pub fn insert_point_cloud_publisher(
        &mut self,
        channel_id: ChannelId,
        publisher: Arc<PointCloudPublisher>,
    ) {
        self.point_cloud_publishers.insert(channel_id, publisher);
    }

    /// Removes the point-cloud transcoding publisher for a channel, if any.
    ///
    /// Dropping the publisher closes its queue and terminates the background
    /// transcoding task.
    pub fn remove_point_cloud_publisher(&mut self, channel_id: &ChannelId) {
        self.point_cloud_publishers.remove(channel_id);
    }

    /// Returns the point-cloud transcoding publisher for a channel, if any.
    pub fn get_point_cloud_publisher(
        &self,
        channel_id: &ChannelId,
    ) -> Option<&Arc<PointCloudPublisher>> {
        self.point_cloud_publishers.get(channel_id)
    }

    /// Returns the advertised channel with the given ID, if any.
    pub fn get_channel(&self, channel_id: &ChannelId) -> Option<Arc<RawChannel>> {
        self.channels.get(channel_id).cloned()
    }

    /// Rewrites compression-enabled channels to advertise the
    /// `foxglove.CompressedPointCloud` schema instead of `foxglove.PointCloud`.
    ///
    /// Keyed on the compression configuration rather than an active publisher, so the
    /// advertised schema is stable regardless of the current subscriber count.
    pub fn rewrite_point_cloud_advertisements(&self, advertise: &mut advertise::Advertise<'_>) {
        for ch in &mut advertise.channels {
            if self
                .point_cloud_compression
                .contains_key(&ChannelId::new(ch.id))
            {
                crate::remote_access::point_cloud_transcode::rewrite_advertisement(ch);
            }
        }
    }

    /// Subscribes a participant (identified by `sid`) to the given channels.
    ///
    /// Returns:
    /// - `first_subscribed`: channel IDs that gained their first subscriber (for context notifications).
    /// - `newly_subscribed_descriptors`: descriptors for all channels where this participant was
    ///   actually added (for listener callbacks). Excludes channels already subscribed to.
    #[must_use]
    pub fn subscribe(
        &mut self,
        sid: &ParticipantSid,
        channel_ids: &[ChannelId],
    ) -> SubscribeResult {
        let mut first_subscribed: SmallVec<[ChannelId; 4]> = SmallVec::new();
        let mut newly_subscribed_descriptors: SmallVec<[ChannelDescriptor; 4]> = SmallVec::new();
        for &channel_id in channel_ids {
            let subscribers = self.subscriptions.entry(channel_id).or_default();
            if subscribers.contains(sid) {
                info!("{sid:?} is already subscribed to channel {channel_id:?}; ignoring");
                continue;
            }
            let is_first = subscribers.is_empty();
            subscribers.push(sid.clone());
            debug!("{sid:?} subscribed to channel {channel_id:?}");
            debug_assert!(
                self.channels.contains_key(&channel_id),
                "Subscribing to channel {channel_id:?} which is not advertised"
            );
            if let Some(descriptor) = self.get_channel_descriptor(&channel_id) {
                newly_subscribed_descriptors.push(descriptor.clone());
            }
            if is_first {
                first_subscribed.push(channel_id);
            }
        }
        SubscribeResult {
            first_subscribed,
            newly_subscribed_descriptors,
        }
    }

    /// Unsubscribes a participant (identified by `sid`) from the given channels.
    ///
    /// Returns:
    /// - `last_unsubscribed`: channel IDs that lost their last subscriber (for context notifications).
    /// - `actually_unsubscribed_descriptors`: descriptors for all channels where this participant
    ///   was actually removed (for listener callbacks). Excludes channels not subscribed to.
    #[must_use]
    pub fn unsubscribe(
        &mut self,
        sid: &ParticipantSid,
        channel_ids: &[ChannelId],
    ) -> UnsubscribeResult {
        let mut last_unsubscribed: SmallVec<[ChannelId; 4]> = SmallVec::new();
        let mut actually_unsubscribed_descriptors: SmallVec<[ChannelDescriptor; 4]> =
            SmallVec::new();
        for &channel_id in channel_ids {
            let Some(subscribers) = self.subscriptions.get_mut(&channel_id) else {
                info!("{sid:?} is not subscribed to channel {channel_id:?}; ignoring");
                continue;
            };
            let Some(pos) = subscribers.iter().position(|s| s == sid) else {
                info!("{sid:?} is not subscribed to channel {channel_id:?}; ignoring");
                continue;
            };
            subscribers.swap_remove(pos);
            debug!("{sid:?} unsubscribed from channel {channel_id:?}");
            debug_assert!(
                self.channels.contains_key(&channel_id),
                "Unsubscribing from channel {channel_id:?} which is not advertised"
            );
            if let Some(descriptor) = self.channels.get(&channel_id).map(|ch| ch.descriptor()) {
                actually_unsubscribed_descriptors.push(descriptor.clone());
            }
            if subscribers.is_empty() {
                last_unsubscribed.push(channel_id);
            }
        }
        UnsubscribeResult {
            last_unsubscribed,
            actually_unsubscribed_descriptors,
        }
    }

    /// Returns the total number of active participant subscriptions across all channels.
    pub fn subscription_count(&self) -> usize {
        self.subscriptions.values().map(|s| s.len()).sum()
    }

    /// Returns the number of active video tracks being published.
    pub fn video_track_count(&self) -> usize {
        self.video_track_sids.len()
    }

    /// Adds a participant (identified by `sid`) to video subscribers for the given channels.
    ///
    /// The caller is responsible for calling [`Self::subscribe`] separately, if necessary.
    ///
    /// Returns channel IDs that gained their first video subscriber.
    #[must_use]
    pub fn subscribe_video(
        &mut self,
        sid: &ParticipantSid,
        channel_ids: &[ChannelId],
    ) -> SmallVec<[ChannelId; 4]> {
        let mut first_subscribed: SmallVec<[ChannelId; 4]> = SmallVec::new();
        for &channel_id in channel_ids {
            let subscribers = self.video_subscribers.entry(channel_id).or_default();
            if subscribers.contains(sid) {
                continue;
            }
            let is_first = subscribers.is_empty();
            subscribers.push(sid.clone());
            if is_first {
                first_subscribed.push(channel_id);
            }
        }
        first_subscribed
    }

    /// Removes a participant (identified by `sid`) from video subscribers for the given channels.
    ///
    /// The caller is responsible for calling [`Self::unsubscribe`] separately, if necessary.
    ///
    /// Returns channel IDs that lost their last video subscriber.
    #[must_use]
    pub fn unsubscribe_video(
        &mut self,
        sid: &ParticipantSid,
        channel_ids: &[ChannelId],
    ) -> SmallVec<[ChannelId; 4]> {
        let mut last_unsubscribed: SmallVec<[ChannelId; 4]> = SmallVec::new();
        for &channel_id in channel_ids {
            let Some(subscribers) = self.video_subscribers.get_mut(&channel_id) else {
                continue;
            };
            let Some(pos) = subscribers.iter().position(|s| s == sid) else {
                continue;
            };
            subscribers.swap_remove(pos);
            if subscribers.is_empty() {
                self.video_subscribers.remove(&channel_id);
                last_unsubscribed.push(channel_id);
            }
        }
        last_unsubscribed
    }

    /// Returns true if a channel has at least one subscriber that is not a video subscriber.
    pub fn has_data_subscribers(&self, channel_id: &ChannelId) -> bool {
        let total = self.subscriptions.get(channel_id).map_or(0, |s| s.len());
        let video = self
            .video_subscribers
            .get(channel_id)
            .map_or(0, |s| s.len());
        debug_assert!(
            video <= total,
            "Video subscribers {video} must be less than or equal to total subscribers {total}"
        );
        total > video
    }

    /// Records which of `channel_ids` are lossy channels with data subscribers, and returns
    /// those that gained their first data subscriber or lost their last one since the last
    /// update.
    ///
    /// Call after changing subscriptions to `channel_ids`.
    #[must_use]
    pub fn update_data_subscribers(&mut self, channel_ids: &[ChannelId]) -> DataSubscriberChanges {
        let mut changes = DataSubscriberChanges::default();
        for &channel_id in channel_ids {
            let subscribed = self.channels.contains_key(&channel_id)
                && self.qos_profile(&channel_id).reliability != Reliability::Reliable
                && self.has_data_subscribers(&channel_id);
            if subscribed {
                if self.data_subscribed.insert(channel_id) {
                    changes.first_subscribed.push(channel_id);
                }
            } else if self.data_subscribed.remove(&channel_id) {
                changes.last_unsubscribed.push(channel_id);
            }
        }
        changes
    }

    /// Returns the data track for a channel if the channel has at least one data subscriber
    /// AND the track has been published. This is the single gate used by `Sink::log`.
    pub fn get_subscribed_data_track(&self, channel_id: &ChannelId) -> Option<&DataTrack> {
        if !self.has_data_subscribers(channel_id) {
            return None;
        }
        self.data_tracks.get(channel_id)
    }

    pub fn insert_data_track(&mut self, channel_id: ChannelId, track: DataTrack) {
        let old = self.data_tracks.insert(channel_id, track);
        debug_assert!(
            old.is_none(),
            "insert_data_track called for channel {channel_id:?} that already has a data track; \
             the old track's background publish task is orphaned"
        );
    }

    pub fn remove_data_track(&mut self, channel_id: &ChannelId) -> Option<DataTrack> {
        self.data_tracks.remove(channel_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::img2yuv::{ImageEncoding, RawImageEncoding};

    fn make_sid(label: &str) -> ParticipantSid {
        crate::remote_access::participant::test_sid(label)
    }

    fn make_channel(topic: &str) -> Arc<RawChannel> {
        use crate::{ChannelBuilder, Context, Schema};
        let ctx = Context::new();
        ChannelBuilder::new(topic)
            .context(&ctx)
            .message_encoding("json")
            .schema(Schema::new("S", "jsonschema", b"{}"))
            .build_raw()
            .unwrap()
    }

    fn make_client_channel(channel_id: u64, topic: &str) -> ChannelDescriptor {
        ChannelDescriptor::new(
            ChannelId::new(channel_id),
            topic.to_string(),
            "json".to_string(),
            Default::default(),
            None,
        )
    }

    // ---- subscribe / unsubscribe ----

    #[test]
    fn first_subscriber_is_reported() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);

        let result = state.subscribe(&sid, &[ch.id()]);
        assert_eq!(result.first_subscribed.as_slice(), &[ch.id()]);
        assert_eq!(result.newly_subscribed_descriptors.len(), 1);
        assert_eq!(result.newly_subscribed_descriptors[0].id(), ch.id());
    }

    #[test]
    fn second_subscriber_is_not_reported_as_first() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);

        let _ = state.subscribe(&sid_a, &[ch.id()]);
        let result = state.subscribe(&sid_b, &[ch.id()]);
        assert!(result.first_subscribed.is_empty());
        assert_eq!(result.newly_subscribed_descriptors.len(), 1);
    }

    #[test]
    fn duplicate_subscribe_is_idempotent() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);

        let _ = state.subscribe(&sid, &[ch.id()]);
        let result = state.subscribe(&sid, &[ch.id()]);
        assert!(result.first_subscribed.is_empty());
        assert!(result.newly_subscribed_descriptors.is_empty());
        assert_eq!(state.subscriptions[&ch.id()].len(), 1);
    }

    #[test]
    fn subscribe_multiple_channels_at_once() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch1 = make_channel("/topic1");
        let ch2 = make_channel("/topic2");
        state.insert_channel(&ch1);
        state.insert_channel(&ch2);

        let result = state.subscribe(&sid, &[ch1.id(), ch2.id()]);
        assert_eq!(result.first_subscribed.len(), 2);
        assert_eq!(result.newly_subscribed_descriptors.len(), 2);
    }

    #[test]
    fn last_unsubscriber_is_reported() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);

        let _ = state.subscribe(&sid, &[ch.id()]);
        let result = state.unsubscribe(&sid, &[ch.id()]);
        assert_eq!(result.last_unsubscribed.as_slice(), &[ch.id()]);
        assert_eq!(result.actually_unsubscribed_descriptors.len(), 1);
    }

    #[test]
    fn unsubscribe_with_remaining_subscribers_is_not_reported() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);

        let _ = state.subscribe(&sid_a, &[ch.id()]);
        let _ = state.subscribe(&sid_b, &[ch.id()]);

        let result = state.unsubscribe(&sid_a, &[ch.id()]);
        assert!(result.last_unsubscribed.is_empty());
        assert_eq!(state.subscriptions[&ch.id()].len(), 1);
    }

    #[test]
    fn unsubscribe_when_not_subscribed_is_noop() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let result = state.unsubscribe(&sid, &[ChannelId::new(1)]);
        assert!(result.last_unsubscribed.is_empty());
    }

    // ---- video subscribers ----

    #[test]
    fn first_video_subscriber_is_reported() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let first = state.subscribe_video(&sid, &[ChannelId::new(1)]);
        assert_eq!(first.as_slice(), &[ChannelId::new(1)]);
    }

    #[test]
    fn last_video_unsubscriber_is_reported() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let _ = state.subscribe_video(&sid, &[ChannelId::new(1)]);
        let last = state.unsubscribe_video(&sid, &[ChannelId::new(1)]);
        assert_eq!(last.as_slice(), &[ChannelId::new(1)]);
    }

    #[test]
    fn video_only_subscriber_is_not_a_data_subscriber() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        let _ = state.subscribe(&sid, &[ch.id()]);
        let _ = state.subscribe_video(&sid, &[ch.id()]);
        assert!(!state.has_data_subscribers(&ch.id()));
    }

    #[test]
    fn switching_from_video_to_data() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        let _ = state.subscribe(&sid, &[ch.id()]);
        let _ = state.subscribe_video(&sid, &[ch.id()]);
        assert!(!state.has_data_subscribers(&ch.id()));
        let _ = state.unsubscribe_video(&sid, &[ch.id()]);
        assert!(state.has_data_subscribers(&ch.id()));
    }

    // ---- cleanup_for_removed_participant ----

    #[test]
    fn cleanup_missing_participant_is_noop() {
        let mut state = ChannelRegistry::new();
        let cleanup = state.cleanup_for_removed_participant(&make_sid("nobody"));
        assert!(cleanup.last_unsubscribed.is_empty());
        assert!(cleanup.last_video_unsubscribed.is_empty());
        assert!(cleanup.subscribed_descriptors.is_empty());
        assert!(cleanup.client_channels.is_empty());
    }

    #[test]
    fn cleanup_sweeps_subscriptions() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        let _ = state.subscribe(&sid, &[ch.id()]);

        let cleanup = state.cleanup_for_removed_participant(&sid);
        assert_eq!(cleanup.last_unsubscribed.as_slice(), &[ch.id()]);
        assert!(!state.has_data_subscribers(&ch.id()));
    }

    #[test]
    fn cleanup_reports_only_last_unsubscribed_channels() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let ch1 = make_channel("/topic1");
        let ch2 = make_channel("/topic2");
        state.insert_channel(&ch1);
        state.insert_channel(&ch2);

        let _ = state.subscribe(&sid_a, &[ch1.id(), ch2.id()]);
        let _ = state.subscribe(&sid_b, &[ch1.id()]);

        let cleanup = state.cleanup_for_removed_participant(&sid_a);
        // ch1 still has bob, so only ch2 should be reported.
        assert_eq!(cleanup.last_unsubscribed.as_slice(), &[ch2.id()]);
        assert_eq!(state.subscriptions[&ch1.id()].len(), 1);
    }

    #[test]
    fn cleanup_sweeps_video_subscriptions() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        let _ = state.subscribe(&sid, &[ch.id()]);
        let _ = state.subscribe_video(&sid, &[ch.id()]);

        let cleanup = state.cleanup_for_removed_participant(&sid);
        assert_eq!(cleanup.last_unsubscribed.as_slice(), &[ch.id()]);
        assert_eq!(cleanup.last_video_unsubscribed.as_slice(), &[ch.id()]);
    }

    #[test]
    fn cleanup_returns_subscribed_descriptors() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch1 = make_channel("/topic1");
        let ch2 = make_channel("/topic2");
        state.insert_channel(&ch1);
        state.insert_channel(&ch2);
        let _ = state.subscribe(&sid, &[ch1.id(), ch2.id()]);

        let cleanup = state.cleanup_for_removed_participant(&sid);
        assert_eq!(cleanup.subscribed_descriptors.len(), 2);
    }

    #[test]
    fn cleanup_sweeps_client_channels() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        state.insert_client_channel(&sid, make_client_channel(1, "/cmd_vel"));
        state.insert_client_channel(&sid, make_client_channel(2, "/joy"));

        let cleanup = state.cleanup_for_removed_participant(&sid);
        assert_eq!(cleanup.client_channels.len(), 2);
        assert!(
            state
                .remove_client_channel(&sid, ChannelId::new(1))
                .is_none(),
            "map entry must be gone",
        );
    }

    #[test]
    fn cleanup_for_mixed_video_preferences() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        let _ = state.subscribe(&sid_a, &[ch.id()]);
        let _ = state.subscribe(&sid_b, &[ch.id()]);
        let _ = state.subscribe_video(&sid_a, &[ch.id()]);

        // Remove alice: channel keeps bob, loses its last video subscriber.
        let cleanup = state.cleanup_for_removed_participant(&sid_a);
        assert!(cleanup.last_unsubscribed.is_empty());
        assert_eq!(cleanup.last_video_unsubscribed.as_slice(), &[ch.id()]);
        assert!(state.has_data_subscribers(&ch.id()));
    }

    // ---- channel + client-channel lookups ----

    #[test]
    fn channel_subscriber_sids_empty_for_unknown_channel() {
        let state = ChannelRegistry::new();
        assert!(
            state
                .channel_subscriber_sids(&ChannelId::new(999))
                .is_empty()
        );
    }

    #[test]
    fn channel_subscriber_sids_returns_subscribers() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        let _ = state.subscribe(&sid_a, &[ch.id()]);
        let _ = state.subscribe(&sid_b, &[ch.id()]);

        let result = state.channel_subscriber_sids(&ch.id());
        assert_eq!(result.len(), 2);
        assert!(result.contains(&sid_a));
        assert!(result.contains(&sid_b));
    }

    #[test]
    fn channel_subscriber_sids_empty_after_remove_channel() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        let _ = state.subscribe(&sid, &[ch.id()]);
        assert_eq!(state.channel_subscriber_sids(&ch.id()).len(), 1);

        state.remove_channel(ch.id());
        assert!(state.channel_subscriber_sids(&ch.id()).is_empty());
    }

    #[test]
    fn insert_client_channel_is_noop_for_duplicate() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_client_channel(1, "/cmd");
        assert!(state.insert_client_channel(&sid, ch.clone()));
        assert!(!state.insert_client_channel(&sid, ch));
    }

    #[test]
    fn remove_client_channel_returns_descriptor() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        state.insert_client_channel(&sid, make_client_channel(1, "/cmd"));
        let removed = state.remove_client_channel(&sid, ChannelId::new(1));
        assert_eq!(removed.unwrap().topic(), "/cmd");
    }

    #[test]
    fn get_client_channel_returns_none_for_unknown() {
        let state = ChannelRegistry::new();
        assert!(
            state
                .get_client_channel(&make_sid("nobody"), ChannelId::new(1))
                .is_none()
        );
    }

    // ---- channels / qos ----

    #[test]
    fn insert_and_query_channel() {
        let mut state = ChannelRegistry::new();
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        assert_eq!(state.channels.len(), 1);
    }

    #[test]
    fn remove_channel_returns_true_when_present() {
        let mut state = ChannelRegistry::new();
        let ch = make_channel("/topic1");
        state.insert_channel(&ch);
        assert!(state.remove_channel(ch.id()));
    }

    #[test]
    fn remove_channel_returns_false_when_absent() {
        let mut state = ChannelRegistry::new();
        assert!(!state.remove_channel(ChannelId::new(999)));
    }

    #[test]
    fn qos_profile_defaults_to_lossy() {
        let state = ChannelRegistry::new();
        assert_eq!(
            state.qos_profile(&ChannelId::new(42)).reliability,
            Reliability::Lossy,
        );
    }

    #[test]
    fn insert_and_retrieve_qos_profile() {
        let mut state = ChannelRegistry::new();
        let ch = make_channel("/config");
        state.insert_channel(&ch);
        let qos = QosProfile::builder()
            .reliability(Reliability::Reliable)
            .build();
        state.insert_qos_profile(ch.id(), qos);
        assert_eq!(
            state.qos_profile(&ch.id()).reliability,
            Reliability::Reliable
        );
    }

    #[test]
    fn remove_channel_cleans_up_qos_profile() {
        let mut state = ChannelRegistry::new();
        let ch = make_channel("/config");
        state.insert_channel(&ch);
        state.insert_qos_profile(
            ch.id(),
            QosProfile::builder()
                .reliability(Reliability::Reliable)
                .build(),
        );
        state.remove_channel(ch.id());
        assert_eq!(state.qos_profile(&ch.id()).reliability, Reliability::Lossy);
    }

    // ---- data_subscriber_sids ----

    #[test]
    fn data_subscriber_sids_empty_when_no_subscribers() {
        let state = ChannelRegistry::new();
        assert!(state.data_subscriber_sids(&ChannelId::new(1)).is_empty());
    }

    #[test]
    fn data_subscriber_sids_returns_data_only_subscribers() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let ch = make_channel("/data");
        state.insert_channel(&ch);
        // Both subscribe (data). Bob also subscribes to video.
        let _ = state.subscribe(&sid_a, &[ch.id()]);
        let _ = state.subscribe(&sid_b, &[ch.id()]);
        let _ = state.subscribe_video(&sid_b, &[ch.id()]);

        let subs = state.data_subscriber_sids(&ch.id());
        assert_eq!(subs.len(), 1);
        assert_eq!(&subs[0], &sid_a);
    }

    // ---- advertise-metadata rendering ----

    #[test]
    fn add_metadata_to_advertisement_injects_video_metadata() {
        let mut state = ChannelRegistry::new();
        let ch = make_channel("/camera");
        state.insert_channel(&ch);
        state.insert_video_schema(ch.id(), VideoInputSchema::FoxgloveRawImage);

        let mut msg = advertise::advertise_channels(std::iter::once(&ch)).into_owned();
        state.add_metadata_to_advertisement(&mut msg);
        assert_eq!(
            msg.channels[0].metadata.get("foxglove.hasVideoTrack"),
            Some(&"true".to_string()),
        );

        state.insert_video_metadata(
            ch.id(),
            VideoMetadata {
                encoding: ImageEncoding::Raw(RawImageEncoding::Rgb8),
                frame_id: "camera_optical_frame".to_string(),
            },
        );
        let mut msg = advertise::advertise_channels(std::iter::once(&ch)).into_owned();
        state.add_metadata_to_advertisement(&mut msg);
        assert_eq!(
            msg.channels[0].metadata.get("foxglove.videoSourceEncoding"),
            Some(&"rgb8".to_string()),
        );
        assert_eq!(
            msg.channels[0].metadata.get("foxglove.videoFrameId"),
            Some(&"camera_optical_frame".to_string()),
        );
    }

    #[test]
    fn add_metadata_to_advertisement_omits_empty_frame_id() {
        let mut state = ChannelRegistry::new();
        let ch = make_channel("/camera");
        state.insert_channel(&ch);
        state.insert_video_schema(ch.id(), VideoInputSchema::FoxgloveRawImage);
        state.insert_video_metadata(
            ch.id(),
            VideoMetadata {
                encoding: ImageEncoding::Raw(RawImageEncoding::Mono8),
                frame_id: String::new(),
            },
        );
        let mut msg = advertise::advertise_channels(std::iter::once(&ch)).into_owned();
        state.add_metadata_to_advertisement(&mut msg);
        assert!(
            !msg.channels[0]
                .metadata
                .contains_key("foxglove.videoFrameId"),
            "empty frame_id should not be advertised",
        );
    }

    mod point_cloud {
        use super::*;
        use crate::Encode;
        use crate::remote_access::PointCloudCompression;
        use crate::remote_access::session::PointCloudPublisher;

        fn make_point_cloud_channel(topic: &str) -> Arc<RawChannel> {
            use crate::{ChannelBuilder, Context};
            let ctx = Context::new();
            ChannelBuilder::new(topic)
                .context(&ctx)
                .message_encoding("protobuf")
                .schema(<crate::messages::PointCloud as Encode>::get_schema().unwrap())
                .build_raw()
                .unwrap()
        }

        fn make_config()
        -> crate::remote_access::point_cloud_compression::PointCloudCompressionConfig {
            crate::remote_access::point_cloud_compression::PointCloudCompressionConfig {
                input_schema: crate::remote_access::point_cloud_transcode::PointCloudInputSchema::FoxgloveProtobuf,
                options: PointCloudCompression::default(),
            }
        }

        fn make_publisher(channel_id: ChannelId) -> Arc<PointCloudPublisher> {
            Arc::new(PointCloudPublisher::new(
                &tokio::runtime::Handle::current(),
                std::sync::Weak::new(),
                channel_id,
                "/cloud".to_string(),
                make_config(),
            ))
        }

        fn make_compression_state() -> PointCloudCompressionState {
            PointCloudCompressionState {
                topic: "/cloud".to_string(),
                config: make_config(),
            }
        }

        #[tokio::test]
        async fn rewrite_replaces_schema_for_compression_enabled_channels() {
            let mut state = ChannelRegistry::new();
            let cloud_ch = make_point_cloud_channel("/cloud");
            let other_ch = make_channel("/other");
            state.insert_channel(&cloud_ch);
            state.insert_channel(&other_ch);
            state.insert_point_cloud_compression(cloud_ch.id(), make_compression_state());

            let mut msg =
                advertise::advertise_channels([&cloud_ch, &other_ch].into_iter()).into_owned();
            state.rewrite_point_cloud_advertisements(&mut msg);

            let adv_cloud = msg
                .channels
                .iter()
                .find(|ch| ch.id == u64::from(cloud_ch.id()))
                .unwrap();
            assert_eq!(adv_cloud.schema_name, "foxglove.CompressedPointCloud");
            assert_eq!(adv_cloud.schema_encoding.as_deref(), Some("protobuf"));
            assert_eq!(
                adv_cloud.metadata.get("foxglove.originalSchemaName"),
                Some(&"foxglove.PointCloud".to_string())
            );
            assert_eq!(
                adv_cloud.decode_schema().unwrap(),
                crate::messages::descriptors::COMPRESSED_POINT_CLOUD,
            );

            let adv_other = msg
                .channels
                .iter()
                .find(|ch| ch.id == u64::from(other_ch.id()))
                .unwrap();
            assert_eq!(adv_other.schema_name, "S");
        }

        #[tokio::test]
        async fn rewrite_is_noop_without_compression_enabled() {
            let mut state = ChannelRegistry::new();
            let cloud_ch = make_point_cloud_channel("/cloud");
            state.insert_channel(&cloud_ch);

            let mut msg = advertise::advertise_channels(std::iter::once(&cloud_ch)).into_owned();
            state.rewrite_point_cloud_advertisements(&mut msg);
            assert_eq!(msg.channels[0].schema_name, "foxglove.PointCloud");
        }

        #[tokio::test]
        async fn rewrite_flips_cdr_channel_encoding_to_protobuf() {
            use crate::{ChannelBuilder, Context, Schema};
            let mut state = ChannelRegistry::new();
            let ctx = Context::new();
            let cloud_ch = ChannelBuilder::new("/cloud")
                .context(&ctx)
                .message_encoding("cdr")
                .schema(Schema::new("sensor_msgs/msg/PointCloud2", "ros2msg", b""))
                .build_raw()
                .unwrap();
            state.insert_channel(&cloud_ch);
            state.insert_point_cloud_compression(
                cloud_ch.id(),
                PointCloudCompressionState {
                    topic: "/cloud".to_string(),
                    config: crate::remote_access::point_cloud_compression::PointCloudCompressionConfig {
                        input_schema: crate::remote_access::point_cloud_transcode::PointCloudInputSchema::Ros2PointCloud2,
                        options: PointCloudCompression::default(),
                    },
                },
            );

            let mut msg = advertise::advertise_channels(std::iter::once(&cloud_ch)).into_owned();
            state.rewrite_point_cloud_advertisements(&mut msg);
            // Transcoded output is always protobuf, so the message encoding is rewritten
            // along with the schema, and the source type is recorded in metadata.
            assert_eq!(msg.channels[0].schema_name, "foxglove.CompressedPointCloud");
            assert_eq!(msg.channels[0].encoding, "protobuf");
            assert_eq!(
                msg.channels[0].metadata.get("foxglove.originalSchemaName"),
                Some(&"sensor_msgs/msg/PointCloud2".to_string())
            );
        }

        #[tokio::test]
        async fn rewrite_does_not_depend_on_active_publisher() {
            // The advertised schema must be stable regardless of subscriber count, so the
            // rewrite is keyed on the compression config, not on a live publisher.
            let mut state = ChannelRegistry::new();
            let cloud_ch = make_point_cloud_channel("/cloud");
            state.insert_channel(&cloud_ch);
            state.insert_point_cloud_compression(cloud_ch.id(), make_compression_state());
            assert!(state.get_point_cloud_publisher(&cloud_ch.id()).is_none());

            let mut msg = advertise::advertise_channels(std::iter::once(&cloud_ch)).into_owned();
            state.rewrite_point_cloud_advertisements(&mut msg);
            assert_eq!(msg.channels[0].schema_name, "foxglove.CompressedPointCloud");
        }

        #[tokio::test]
        async fn publisher_lifecycle_follows_insert_and_remove() {
            let mut state = ChannelRegistry::new();
            let cloud_ch = make_point_cloud_channel("/cloud");
            state.insert_channel(&cloud_ch);
            state.insert_point_cloud_compression(cloud_ch.id(), make_compression_state());
            assert!(state.get_point_cloud_compression(&cloud_ch.id()).is_some());

            state.insert_point_cloud_publisher(cloud_ch.id(), make_publisher(cloud_ch.id()));
            assert!(state.get_point_cloud_publisher(&cloud_ch.id()).is_some());

            // Dropping the publisher (last unsubscribe) keeps the compression config.
            state.remove_point_cloud_publisher(&cloud_ch.id());
            assert!(state.get_point_cloud_publisher(&cloud_ch.id()).is_none());
            assert!(state.get_point_cloud_compression(&cloud_ch.id()).is_some());
        }

        #[tokio::test]
        async fn remove_channel_drops_publisher_and_compression() {
            let mut state = ChannelRegistry::new();
            let cloud_ch = make_point_cloud_channel("/cloud");
            state.insert_channel(&cloud_ch);
            state.insert_point_cloud_compression(cloud_ch.id(), make_compression_state());
            state.insert_point_cloud_publisher(cloud_ch.id(), make_publisher(cloud_ch.id()));
            assert!(state.get_point_cloud_publisher(&cloud_ch.id()).is_some());

            state.remove_channel(cloud_ch.id());
            assert!(state.get_point_cloud_publisher(&cloud_ch.id()).is_none());
            assert!(state.get_point_cloud_compression(&cloud_ch.id()).is_none());
        }
    }

    #[test]
    fn remove_video_metadata_clears_from_advertisement() {
        let mut state = ChannelRegistry::new();
        let ch = make_channel("/camera");
        state.insert_channel(&ch);
        state.insert_video_schema(ch.id(), VideoInputSchema::FoxgloveRawImage);
        state.insert_video_metadata(
            ch.id(),
            VideoMetadata {
                encoding: ImageEncoding::Raw(RawImageEncoding::Rgb8),
                frame_id: "frame".to_string(),
            },
        );
        state.remove_video_metadata(&ch.id());

        let mut msg = advertise::advertise_channels(std::iter::once(&ch)).into_owned();
        state.add_metadata_to_advertisement(&mut msg);
        assert_eq!(
            msg.channels[0].metadata.get("foxglove.hasVideoTrack"),
            Some(&"true".to_string()),
        );
        assert!(
            !msg.channels[0]
                .metadata
                .contains_key("foxglove.videoSourceEncoding")
        );
    }

    #[test]
    fn data_subscriber_changes_follow_first_and_last_data_subscriber() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let ch = make_channel("/topic");
        state.insert_channel(&ch);
        let ids = [ch.id()];

        let _ = state.subscribe(&sid_a, &ids);
        let changes = state.update_data_subscribers(&ids);
        assert_eq!(changes.first_subscribed.as_slice(), &ids);
        assert!(changes.last_unsubscribed.is_empty());

        let _ = state.subscribe(&sid_b, &ids);
        assert_eq!(state.update_data_subscribers(&ids), Default::default());
        let _ = state.unsubscribe(&sid_a, &ids);
        assert_eq!(state.update_data_subscribers(&ids), Default::default());

        let _ = state.unsubscribe(&sid_b, &ids);
        let changes = state.update_data_subscribers(&ids);
        assert!(changes.first_subscribed.is_empty());
        assert_eq!(changes.last_unsubscribed.as_slice(), &ids);
    }

    #[test]
    fn data_subscriber_changes_skip_reliable_and_video_only_channels() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let reliable = make_channel("/config");
        let video = make_channel("/camera");
        state.insert_channel(&reliable);
        state.insert_channel(&video);
        state.insert_qos_profile(
            reliable.id(),
            QosProfile::builder()
                .reliability(Reliability::Reliable)
                .build(),
        );
        let ids = [reliable.id(), video.id()];

        let _ = state.subscribe(&sid, &ids);
        let _ = state.subscribe_video(&sid, &[video.id()]);
        assert_eq!(state.update_data_subscribers(&ids), Default::default());
    }

    #[test]
    fn data_subscriber_changes_on_switch_between_video_and_data() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/camera");
        state.insert_channel(&ch);
        let ids = [ch.id()];

        let _ = state.subscribe(&sid, &ids);
        assert_eq!(
            state
                .update_data_subscribers(&ids)
                .first_subscribed
                .as_slice(),
            &ids
        );

        let _ = state.subscribe(&sid, &ids);
        let _ = state.subscribe_video(&sid, &ids);
        assert_eq!(
            state
                .update_data_subscribers(&ids)
                .last_unsubscribed
                .as_slice(),
            &ids
        );

        let _ = state.unsubscribe_video(&sid, &ids);
        assert_eq!(
            state
                .update_data_subscribers(&ids)
                .first_subscribed
                .as_slice(),
            &ids
        );
    }

    #[test]
    fn cleanup_reports_last_data_unsubscribed_channels() {
        let mut state = ChannelRegistry::new();
        let sid_a = make_sid("alice");
        let sid_b = make_sid("bob");
        let data = make_channel("/topic");
        let shared = make_channel("/shared");
        let video = make_channel("/camera");
        for ch in [&data, &shared, &video] {
            state.insert_channel(ch);
        }
        let ids = [data.id(), shared.id(), video.id()];

        let _ = state.subscribe(&sid_a, &ids);
        let _ = state.subscribe_video(&sid_a, &[video.id()]);
        let _ = state.subscribe(&sid_b, &[shared.id()]);
        let _ = state.update_data_subscribers(&ids);

        let cleanup = state.cleanup_for_removed_participant(&sid_a);
        assert_eq!(cleanup.last_data_unsubscribed.as_slice(), &[data.id()]);
    }

    #[test]
    fn removed_channel_is_no_longer_data_subscribed() {
        let mut state = ChannelRegistry::new();
        let sid = make_sid("alice");
        let ch = make_channel("/topic");
        state.insert_channel(&ch);
        let ids = [ch.id()];
        let _ = state.subscribe(&sid, &ids);
        let _ = state.update_data_subscribers(&ids);

        assert!(state.remove_channel(ch.id()));
        assert_eq!(state.update_data_subscribers(&ids), Default::default());
    }
}
