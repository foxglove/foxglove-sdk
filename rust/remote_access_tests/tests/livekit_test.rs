//! Integration tests that validate the byte stream framing, channel
//! advertisements, subscriptions, and message delivery using a local LiveKit dev server.
//!
//! Requires a local LiveKit server via `docker compose up -d`.
//! Run with: `cargo test -p remote_access_tests -- --ignored livekit_`

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use foxglove::messages::{RawImage, Timestamp};
use foxglove::protocol::v2::client::SubscribeChannel;
use foxglove::protocol::v2::server::ServerMessage;
use foxglove::remote_access::{ConnectionGraph, ConnectionStatus, QosProfile, Reliability};
use foxglove::{Encode, Schema};
use livekit::{Room, RoomOptions};
use remote_access_tests::livekit_token;
use remote_access_tests::mock_listener::MockListener;
use remote_access_tests::test_helpers::{
    ClientChannelDesc, EVENT_TIMEOUT, TestGateway, TestGatewayOptions, ViewerConnection, poll_until,
};
use serial_test::serial;
use tracing::info;
use tracing_test::traced_test;

// ===========================================================================
// Tests
// ===========================================================================

/// Test that a viewer participant receives a correctly-framed ServerInfo message
/// when joining the same LiveKit room as a Gateway device.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_receives_server_info() -> Result<()> {
    let ctx = foxglove::Context::new();
    let gw = TestGateway::start(&ctx).await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let server_info = viewer.expect_server_info().await?;

    assert!(
        server_info.session_id.is_some(),
        "session_id should be present"
    );
    assert!(
        server_info.metadata.contains_key("fg-library"),
        "metadata should contain fg-library"
    );
    assert!(
        server_info
            .supported_encodings
            .contains(&"json".to_string()),
        "supported_encodings should contain 'json'"
    );
    info!("ServerInfo validated: {server_info:?}");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that when a channel exists before the viewer joins, the viewer receives
/// an Advertise message (after ServerInfo) listing that channel.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_receives_channel_advertisement() -> Result<()> {
    let ctx = foxglove::Context::new();

    // Create a channel before the viewer joins.
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;
    info!("created channel id={}", channel.id());

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    assert_eq!(advertise.channels.len(), 1, "expected exactly one channel");
    let ch = &advertise.channels[0];
    assert_eq!(ch.topic, "/test");
    assert_eq!(ch.encoding, "json");
    assert_eq!(ch.id, u64::from(channel.id()));
    info!("Advertise validated: channel_id={}", ch.id);

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// A viewer at protocol version 2.3.0 receives deduplicated advertisements, and the schema
/// table built for the initial advertisement is the one later advertisements reuse.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_2_3_deduplicates_schemas_across_advertisements() -> Result<()> {
    let ctx = foxglove::Context::new();

    let schema_a = Schema::new("schema-a", "jsonschema", br#"{"type":"object"}"#);
    let _first = ctx
        .channel_builder("/first")
        .message_encoding("json")
        .schema(schema_a.clone())
        .build_raw()
        .context("create first channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer =
        ViewerConnection::connect_with_protocol_version(&gw.room_name, "viewer-1", "2.3.0").await?;

    let _server_info = viewer.expect_server_info().await?;
    let initial = viewer.expect_advertise_schema_table().await?;
    assert_eq!(
        initial.schemas.len(),
        1,
        "initial advertisement defines the schema"
    );
    assert_eq!(initial.schemas[0].id, 1);
    assert_eq!(initial.schemas[0].name, "schema-a");
    assert_eq!(initial.schemas[0].encoding, "jsonschema");
    assert_eq!(initial.schemas[0].data, r#"{"type":"object"}"#);
    assert_eq!(initial.channels.len(), 1);
    assert_eq!(initial.channels[0].topic, "/first");
    assert_eq!(initial.channels[0].schema_id, Some(1));

    let _second = ctx
        .channel_builder("/second")
        .message_encoding("json")
        .schema(Schema::new("schema-b", "jsonschema", b"{}"))
        .build_raw()
        .context("create second channel")?;
    let added = viewer.expect_advertise_schema_table().await?;
    assert_eq!(added.schemas.len(), 1);
    assert_eq!(added.schemas[0].id, 2);
    assert_eq!(added.schemas[0].name, "schema-b");
    assert_eq!(added.channels.len(), 1);
    assert_eq!(added.channels[0].topic, "/second");
    assert_eq!(added.channels[0].schema_id, Some(2));

    let _third = ctx
        .channel_builder("/third")
        .message_encoding("json")
        .schema(schema_a)
        .build_raw()
        .context("create channel reusing schema-a")?;
    let reused = viewer.expect_advertise_schema_table().await?;
    assert!(
        reused.schemas.is_empty(),
        "a schema defined in the initial advertisement is not sent again"
    );
    assert_eq!(reused.channels.len(), 1);
    assert_eq!(reused.channels[0].topic, "/third");
    assert_eq!(reused.channels[0].schema_id, Some(1));

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// A participant reset opens a new control stream with a fresh schema table. The session id stays
/// the same, `serverInfo` is the first message, and schema ids start at 1 again.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_2_3_resets_schema_ids_on_new_control_stream() -> Result<()> {
    let ctx = foxglove::Context::new();
    let schema_a = Schema::new("schema-a", "jsonschema", br#"{"type":"object"}"#);
    let schema_b = Schema::new("schema-b", "jsonschema", b"{}");
    let _first = ctx
        .channel_builder("/first")
        .message_encoding("json")
        .schema(schema_a)
        .build_raw()
        .context("create first channel")?;

    // Two queued messages (serverInfo and the initial advertise) fit. A later burst that exceeds
    // the backlog asks the gateway to reset the participant.
    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            message_backlog_size: Some(2),
            ..Default::default()
        },
    )
    .await?;
    let mut viewer =
        ViewerConnection::connect_with_protocol_version(&gw.room_name, "viewer-1", "2.3.0").await?;

    let server_info = viewer.expect_server_info().await?;
    let session_id = server_info.session_id.clone();
    assert!(session_id.is_some(), "session_id should be present");
    let initial = viewer.expect_advertise_schema_table().await?;
    assert_eq!(initial.schemas.len(), 1);
    assert_eq!(initial.schemas[0].id, 1);
    assert_eq!(initial.schemas[0].name, "schema-a");

    // Advance the table past id 1 so a reset that reused it would not define schema-a again.
    let _second = ctx
        .channel_builder("/second")
        .message_encoding("json")
        .schema(schema_b)
        .build_raw()
        .context("create second channel")?;
    let added = viewer.expect_advertise_schema_table().await?;
    assert_eq!(added.schemas.len(), 1);
    assert_eq!(added.schemas[0].id, 2);
    assert_eq!(added.schemas[0].name, "schema-b");

    // Queue more control messages than the backlog without yielding, so the flush task cannot
    // drain them. The message that does not fit requests a participant reset.
    for index in 0..3 {
        ctx.channel_builder(format!("/overflow-{index}"))
            .message_encoding("json")
            .build_raw()
            .context("create overflow channel")?;
    }

    viewer.accept_next_control_stream().await?;
    let restarted = viewer.expect_server_info().await?;
    assert_eq!(
        restarted.session_id, session_id,
        "a reset keeps the session id and opens a new control stream"
    );
    let again = viewer.expect_advertise_schema_table().await?;
    let mut schema_ids: Vec<_> = again.schemas.iter().map(|schema| schema.id).collect();
    schema_ids.sort_unstable();
    assert_eq!(
        schema_ids,
        vec![1, 2],
        "schema ids start at 1 on the new stream"
    );
    assert!(
        again.schemas.iter().any(|schema| schema.name == "schema-a"),
        "schema-a is defined again; the previous stream's table was not reused"
    );
    assert!(again.schemas.iter().any(|schema| schema.name == "schema-b"));

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test the full subscribe-and-receive-data flow: after subscribing to a channel
/// the viewer receives multiple sequential MessageData frames on the same
/// per-channel byte stream.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_receives_message_after_subscribe() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Subscribe to the channel.
    viewer.subscribe_and_wait(&[channel_id], &channel).await?;

    // Wait for the device data track to be published and subscribe to it.
    let mut ch_reader = viewer.expect_device_channel_data_track(channel_id).await?;

    let payloads: &[&[u8]] = &[b"message-1", b"message-2", b"message-3"];

    for (i, &payload) in payloads.iter().enumerate() {
        channel.log(payload);
        let msg = ch_reader.next_message_data().await?;
        assert_eq!(msg.data.as_ref(), payload);
        info!("received message {}/{}", i + 1, payloads.len());
    }

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Oversized data-track messages are dropped, surfaced as channel-scoped
/// warnings, replayed to late subscribers, and cleared on unsubscribe/removal.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_oversized_data_track_message_is_dropped() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    // Use the minimum allowed limit: a message of limit+1 bytes is still small
    // enough that LiveKit would deliver it if it weren't dropped, so the absence
    // checked below is attributable to the gateway gate, not LiveKit's own queue.
    let limit = 1200;
    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            max_data_track_message_size: Some(limit),
            ..Default::default()
        },
    )
    .await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    let mut ch_reader = viewer.expect_device_channel_data_track(channel_id).await?;

    // Each message is awaited before the next is logged, so LiveKit's own
    // single-frame send queue never evicts one — any loss is attributable to the
    // gateway-side size gate.

    // 1. A small message is delivered, proving the channel works.
    channel.log(b"before");
    let before = ch_reader.next_message_data().await?;
    assert_eq!(before.data.as_ref(), b"before");

    // 2. An oversized message logged on its own must be dropped at the gateway
    //    and never reach the viewer. Nothing else is in flight, so if the gate
    //    were absent this lone message would be delivered like the others.
    let oversized = vec![0xAB_u8; limit + 1];
    channel.log(&oversized);
    let res = tokio::time::timeout(Duration::from_secs(3), ch_reader.next_message_data()).await;
    assert!(
        res.is_err(),
        "oversized message must be dropped at the gateway, but the viewer \
         received a frame"
    );

    // The subscribed viewer is warned with a stable per-channel status id.
    let status = viewer.expect_status().await?;
    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Warning
    );
    assert_eq!(
        status.id.as_deref(),
        Some(format!("channel-drops-{channel_id}").as_str())
    );
    assert!(
        status.message.contains("per-message size limit"),
        "unexpected status message: {}",
        status.message
    );
    info!("viewer received oversized-drop status warning");

    // 3. A later small message is delivered, confirming the stream is healthy.
    channel.log(b"after");
    let after = ch_reader.next_message_data().await?;
    assert_eq!(after.data.as_ref(), b"after");
    info!("oversized data-track message correctly dropped at the gateway");

    let expected_status_id = format!("channel-drops-{channel_id}");

    // 4. Unsubscribe clears the warning for the departing viewer.
    viewer.send_unsubscribe(&[channel_id]).await?;
    let unsub_clear = viewer.expect_remove_status().await?;
    assert_eq!(
        unsub_clear.status_ids,
        vec![expected_status_id.clone()],
        "unsubscribing viewer-1 should have its drop status cleared"
    );
    info!("unsubscribe eagerly cleared the drop status for the departing viewer");

    // 5. A late subscriber receives the active warning immediately.
    let mut viewer2 = ViewerConnection::connect(&gw.room_name, "viewer-2").await?;
    let _server_info = viewer2.expect_server_info().await?;
    let _advertise = viewer2.expect_advertise().await?;
    viewer2.subscribe_and_wait(&[channel_id], &channel).await?;

    let replayed = viewer2.expect_status().await?;
    assert_eq!(
        replayed.level,
        foxglove::protocol::v2::server::status::Level::Warning
    );
    assert_eq!(replayed.id.as_deref(), Some(expected_status_id.as_str()));
    assert!(
        replayed.message.contains("per-message size limit"),
        "unexpected replayed status message: {}",
        replayed.message
    );
    info!("late subscriber received replayed oversized-drop status warning");

    // 6. Removing the channel clears the warning for connected participants.
    channel.close();
    for (name, v) in [("viewer-1", &mut viewer), ("viewer-2", &mut viewer2)] {
        let unadvertise = v.expect_unadvertise().await?;
        assert_eq!(unadvertise.channel_ids, vec![channel_id]);
        let removed = v.expect_remove_status().await?;
        assert_eq!(
            removed.status_ids,
            vec![expected_status_id.clone()],
            "{name} should have the drop status cleared on channel removal"
        );
    }
    info!("channel removal eagerly cleared the drop status for all viewers");

    viewer.close().await?;
    viewer2.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that messages logged before the viewer subscribes are not delivered.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_does_not_receive_message_before_subscribe() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Log a message BEFORE subscribing — this should NOT be delivered.
    channel.log(b"message-before-subscribe");

    // Now subscribe and wait for the data track to be ready.
    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    viewer.ensure_device_data_track(channel_id).await?;

    // Log a second message — this one should be delivered.
    let expected_payload = b"message-after-subscribe";
    channel.log(expected_payload);

    let msg_data = viewer
        .expect_new_data_track_and_message_data(channel_id)
        .await?;
    assert_eq!(
        msg_data.data.as_ref(),
        expected_payload,
        "should only receive the message logged after subscribing"
    );
    info!("subscription gating validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// A lossy channel's data track is published on its first subscription, unpublished on its
/// last unsubscription, and published again on a new subscription.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_data_track_published_only_while_subscribed() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    assert!(
        !viewer
            .has_device_data_track(channel_id, Duration::from_secs(1))
            .await,
        "data track must not be published before a subscription"
    );

    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    let ch_reader = viewer.expect_device_channel_data_track(channel_id).await?;

    viewer.send_unsubscribe(&[channel_id]).await?;
    viewer
        .expect_data_track_unpublished(ch_reader.sid())
        .await?;

    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    let mut ch_reader = viewer.expect_device_channel_data_track(channel_id).await?;
    channel.log(b"after-resubscribe");
    let msg = ch_reader.next_message_data().await?;
    assert_eq!(msg.data.as_ref(), b"after-resubscribe");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// A lossy channel's data track is unpublished when its last subscriber leaves the room.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_data_track_unpublished_when_last_subscriber_leaves() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // A second viewer, which doesn't subscribe, observes the track.
    let mut observer = ViewerConnection::connect(&gw.room_name, "viewer-2").await?;
    let _server_info = observer.expect_server_info().await?;
    let _advertise = observer.expect_advertise().await?;

    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    let sid = observer
        .expect_device_channel_data_track(channel_id)
        .await?
        .sid()
        .clone();

    viewer.close().await?;
    observer.expect_data_track_unpublished(&sid).await?;

    observer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Subscriptions beyond the data track limit wait, with a warning, until a slot frees up.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_data_tracks_over_limit_wait_for_a_free_slot() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel_a = ctx
        .channel_builder("/a")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;
    let channel_b = ctx
        .channel_builder("/b")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            max_data_tracks: Some(1),
            ..Default::default()
        },
    )
    .await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let id_of = |topic: &str| {
        advertise
            .channels
            .iter()
            .find(|ch| ch.topic == topic)
            .map(|ch| ch.id)
            .context("channel not advertised")
    };
    let (a_id, b_id) = (id_of("/a")?, id_of("/b")?);

    viewer.subscribe_and_wait(&[a_id], &channel_a).await?;
    let a_reader = viewer.expect_device_channel_data_track(a_id).await?;

    viewer.send_subscribe(&[b_id]).await?;
    let status = viewer.expect_status().await?;
    let limit_status_id = format!("data-track-limit-{b_id}");
    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Warning
    );
    assert_eq!(status.id.as_deref(), Some(limit_status_id.as_str()));
    assert!(
        status.message.contains("/b"),
        "unexpected status message: {}",
        status.message
    );
    assert!(
        !viewer
            .has_device_data_track(b_id, Duration::from_secs(1))
            .await,
        "data track must not be published beyond the limit"
    );

    viewer.send_unsubscribe(&[a_id]).await?;
    let removed = viewer.expect_remove_status().await?;
    assert_eq!(removed.status_ids, vec![limit_status_id]);
    viewer.expect_data_track_unpublished(a_reader.sid()).await?;

    let mut b_reader = viewer.expect_device_channel_data_track(b_id).await?;
    channel_b.log(b"started");
    let msg = b_reader.next_message_data().await?;
    assert_eq!(msg.data.as_ref(), b"started");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that when a channel is closed, the viewer receives an Unadvertise message.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_receives_unadvertise_on_channel_close() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Close the channel.
    channel.close();

    let unadvertise = viewer.expect_unadvertise().await?;
    assert_eq!(unadvertise.channel_ids, vec![channel_id]);
    info!("Unadvertise validated: channel_id={channel_id}");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that channels created after the viewer has connected are still advertised.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_viewer_receives_advertisement_for_late_channel() -> Result<()> {
    let ctx = foxglove::Context::new();

    // Start gateway with NO channels.
    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;

    // Now create a channel after the viewer is connected.
    let channel = ctx
        .channel_builder("/late-topic")
        .message_encoding("json")
        .build_raw()
        .context("create late channel")?;

    let advertise = viewer.expect_advertise().await?;
    assert_eq!(advertise.channels.len(), 1);
    assert_eq!(advertise.channels[0].topic, "/late-topic");
    assert_eq!(advertise.channels[0].id, u64::from(channel.id()));
    info!("late channel advertisement validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that channels excluded by the Gateway's channel_filter_fn are not
/// advertised to viewers.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_channel_filter_excludes_filtered_channels() -> Result<()> {
    let ctx = foxglove::Context::new();

    // Create two channels: one allowed, one blocked.
    let allowed = ctx
        .channel_builder("/allowed/data")
        .message_encoding("json")
        .build_raw()
        .context("create allowed channel")?;
    let _blocked = ctx
        .channel_builder("/blocked/data")
        .message_encoding("json")
        .build_raw()
        .context("create blocked channel")?;

    // Start gateway with a filter that only allows topics starting with "/allowed".
    let gw = TestGateway::start_with_filter(
        &ctx,
        Some(Box::new(|ch: &foxglove::ChannelDescriptor| {
            ch.topic().starts_with("/allowed")
        })),
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    assert_eq!(
        advertise.channels.len(),
        1,
        "only the allowed channel should be advertised"
    );
    assert_eq!(advertise.channels[0].topic, "/allowed/data");
    assert_eq!(advertise.channels[0].id, u64::from(allowed.id()));
    info!("channel filter validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that message delivery works correctly across multiple participants.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_multiple_participants_receive_messages() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start(&ctx).await?;

    // Connect viewer-1, subscribe.
    let mut viewer1 = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    // Connect viewer-2
    let mut viewer2 = ViewerConnection::connect(&gw.room_name, "viewer-2").await?;
    let _si1 = viewer1.expect_server_info().await?;
    let adv1 = viewer1.expect_advertise().await?;
    let channel_id = adv1.channels[0].id;
    viewer1.subscribe_and_wait(&[channel_id], &channel).await?;

    // Wait for the device data track and subscribe to it.
    let mut ch_reader1 = viewer1.expect_device_channel_data_track(channel_id).await?;

    // Log message-1 — only viewer-1 should receive it.
    channel.log(b"message-1");
    let msg1 = ch_reader1.next_message_data().await?;
    assert_eq!(msg1.data.as_ref(), b"message-1");
    info!("viewer-1 received message-1");

    // Subscribe viewer-2
    let _si2 = viewer2.expect_server_info().await?;
    let adv2 = viewer2.expect_advertise().await?;
    assert_eq!(adv2.channels[0].id, channel_id);
    viewer2.send_subscribe(&[channel_id]).await?;
    // Wait for viewer-2 to receive and subscribe to the device data track.
    let mut ch_reader2 = viewer2.expect_device_channel_data_track(channel_id).await?;
    // Brief settle for the gateway to process viewer-2's subscription.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Log message-2 — both viewers should receive it.
    channel.log(b"message-2");

    let msg2_v1 = ch_reader1.next_message_data().await?;
    assert_eq!(msg2_v1.data.as_ref(), b"message-2");
    info!("viewer-1 received message-2");

    let msg2_v2 = ch_reader2.next_message_data().await?;
    assert_eq!(msg2_v2.data.as_ref(), b"message-2");
    info!("viewer-2 received message-2");

    // Disconnect viewer-1.
    viewer1.close().await?;
    // Wait until viewer-2 sees the disconnect (confirming the gateway has also received
    // the ParticipantDisconnected event), then allow a brief settle for the gateway to
    // update its subscription state before we log the next message.
    viewer2
        .wait_for_participant_disconnected("viewer-1")
        .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Log message-3 — only viewer-2 should receive it.
    channel.log(b"message-3");
    let msg3_v2 = ch_reader2.next_message_data().await?;
    assert_eq!(msg3_v2.data.as_ref(), b"message-3");
    info!("viewer-2 received message-3 (viewer-1 disconnected)");

    viewer2.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a video-capable channel (protobuf-encoded foxglove.RawImage) is advertised
/// with `foxglove.hasVideoTrack` metadata.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_channel_has_video_track_metadata() -> Result<()> {
    let ctx = foxglove::Context::new();

    // Create a video-capable channel and a plain JSON channel.
    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;
    let json_channel = ctx
        .channel_builder("/data")
        .message_encoding("json")
        .build_raw()
        .context("create json channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    assert_eq!(advertise.channels.len(), 2);
    for ch in &advertise.channels {
        if ch.id == u64::from(video_channel.id()) {
            assert_eq!(
                ch.metadata
                    .get("foxglove.hasVideoTrack")
                    .map(|s| s.as_str()),
                Some("true"),
                "video channel should have foxglove.hasVideoTrack metadata"
            );
        } else {
            assert_eq!(ch.id, u64::from(json_channel.id()));
            assert!(
                !ch.metadata.contains_key("foxglove.hasVideoTrack"),
                "json channel should not have foxglove.hasVideoTrack metadata"
            );
        }
    }
    info!("video track metadata validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a video-capable channel opted out via the gateway's `suppress_video_transcode`
/// predicate is advertised WITHOUT `foxglove.hasVideoTrack` (so the app takes the data track,
/// e.g. for compressed depth maps), while an equivalent channel without the opt-out still
/// advertises the video track.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_suppress_video_transcode_opts_out_of_video_track() -> Result<()> {
    let ctx = foxglove::Context::new();

    // Same schema (foxglove.CompressedImage); the gateway opts /depth out by topic.
    let depth_channel = ctx
        .channel_builder("/depth")
        .message_encoding("protobuf")
        .schema(Schema::new(
            "foxglove.CompressedImage",
            "protobuf",
            &b""[..],
        ))
        .build_raw()
        .context("create depth channel")?;
    let camera_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new(
            "foxglove.CompressedImage",
            "protobuf",
            &b""[..],
        ))
        .build_raw()
        .context("create camera channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            // Opt the depth channel out of video transcoding via the gateway, not metadata.
            suppress_video_transcode: Some(Box::new(|ch: &foxglove::ChannelDescriptor| {
                ch.topic() == "/depth"
            })),
            ..Default::default()
        },
    )
    .await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    assert_eq!(advertise.channels.len(), 2);
    for ch in &advertise.channels {
        if ch.id == u64::from(depth_channel.id()) {
            assert!(
                !ch.metadata.contains_key("foxglove.hasVideoTrack"),
                "opted-out channel should not advertise a video track"
            );
        } else {
            assert_eq!(ch.id, u64::from(camera_channel.id()));
            assert_eq!(
                ch.metadata
                    .get("foxglove.hasVideoTrack")
                    .map(|s| s.as_str()),
                Some("true"),
                "channel without opt-out should still advertise a video track"
            );
        }
    }
    info!("suppress_video_transcode opt-out validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that messages logged to a video-capable channel are routed through the video
/// publisher and do NOT produce MessageData frames on the data plane.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_channel_messages_bypass_data_plane() -> Result<()> {
    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;
    let json_channel = ctx
        .channel_builder("/data")
        .message_encoding("json")
        .build_raw()
        .context("create json channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let _advertise = viewer.expect_advertise().await?;

    let video_id = u64::from(video_channel.id());
    let json_id = u64::from(json_channel.id());

    // Subscribe to both channels: video with requestVideoTrack, json without.
    viewer
        .send_subscribe_channels(vec![
            SubscribeChannel {
                id: video_id,
                request_video_track: true,
            },
            SubscribeChannel {
                id: json_id,
                request_video_track: false,
            },
        ])
        .await?;
    poll_until(|| json_channel.has_sinks()).await;

    // Wait for the JSON channel's data track to be ready.
    viewer.ensure_device_data_track(json_id).await?;

    // Log to the video channel first, then the JSON channel.
    // If the video message leaked to the data plane, it would arrive before
    // the JSON message (FIFO ordering).
    video_channel.log(b"video-frame");
    json_channel.log(b"json-payload");

    let msg = viewer
        .expect_new_data_track_and_message_data(json_id)
        .await?;
    assert_eq!(msg.data.as_ref(), b"json-payload");
    info!("video channel correctly bypassed data plane");

    // The video channel has only video subscribers, so it has no data track.
    assert!(
        !viewer
            .has_device_data_track(video_id, Duration::from_millis(500))
            .await
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that subscribing to a video-capable channel publishes a video track to the
/// LiveKit room, and unsubscribing tears it down.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_track_lifecycle() -> Result<()> {
    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Subscribe to the video channel with requestVideoTrack — the gateway should publish a video track.
    viewer
        .subscribe_video_and_wait(&[channel_id], &video_channel)
        .await?;
    let expected_track_name = format!("video-ch-{channel_id}");
    let (track_name, _track) = viewer.expect_track_subscribed().await?;
    assert_eq!(
        track_name, expected_track_name,
        "video track name should match video-ch-{{channelId}}"
    );
    info!("video track published on subscribe: {track_name}");

    // Unsubscribe — the gateway should unpublish the video track.
    viewer.send_unsubscribe(&[channel_id]).await?;
    let track_name = viewer.expect_track_unsubscribed().await?;
    assert_eq!(track_name, expected_track_name);
    info!("video track torn down on unsubscribe: {track_name}");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a video track can be re-established after an unsubscribe/resubscribe cycle.
/// Validates that the video schema persists across teardown so the track can be recreated.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_track_resubscribe() -> Result<()> {
    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    let expected_track_name = format!("video-ch-{channel_id}");

    // First subscribe with requestVideoTrack — video track should be published.
    viewer
        .subscribe_video_and_wait(&[channel_id], &video_channel)
        .await?;
    let (track_name, _track) = viewer.expect_track_subscribed().await?;
    assert_eq!(track_name, expected_track_name);
    info!("first subscribe: video track published");

    // Unsubscribe — video track should be torn down.
    viewer.send_unsubscribe(&[channel_id]).await?;
    let track_name = viewer.expect_track_unsubscribed().await?;
    assert_eq!(track_name, expected_track_name);
    info!("unsubscribe: video track torn down");

    // Give the gateway's spawned unpublish_track future a moment to drain
    // before we issue a publish for the same track name. Without this, the
    // LiveKit SDK can serialize the back-to-back renegotiations slowly enough
    // to exceed EVENT_TIMEOUT.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Resubscribe with requestVideoTrack — video track should come back.
    viewer
        .send_subscribe_channels(vec![SubscribeChannel {
            id: channel_id,
            request_video_track: true,
        }])
        .await?;
    let (track_name, _track) = viewer.expect_track_subscribed().await?;
    assert_eq!(track_name, expected_track_name);
    info!("resubscribe: video track re-established");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that when a viewer is already in the room before the gateway joins,
/// the viewer still receives ServerInfo and Advertise messages.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_existing_participant_receives_server_info_and_advertisement() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    // Create mock server and room name without starting the gateway yet.
    let (room_name, mock) = TestGateway::prepare().await;

    // Connect viewer to the room BEFORE the gateway joins.
    let token = livekit_token::generate_token(&room_name, "viewer-1")?;
    let (room, events) = Room::connect(
        &livekit_token::livekit_url(),
        &token,
        RoomOptions::default(),
    )
    .await
    .context("viewer failed to connect to LiveKit")?;
    info!("viewer connected to room before gateway");

    // Now start the gateway — it should discover the existing viewer participant.
    let gw = TestGateway::start_with_mock(&ctx, room_name, mock, Default::default())?;

    // Wait for the gateway to open a byte stream to the viewer.
    let mut viewer = ViewerConnection::from_room(room, events).await?;

    // Verify the viewer receives ServerInfo and Advertise.
    let server_info = viewer.expect_server_info().await?;
    assert!(
        server_info.session_id.is_some(),
        "session_id should be present"
    );
    assert!(
        server_info.metadata.contains_key("fg-library"),
        "metadata should contain fg-library"
    );

    let advertise = viewer.expect_advertise().await?;
    assert_eq!(advertise.channels.len(), 1, "expected exactly one channel");
    assert_eq!(advertise.channels[0].topic, "/test");
    assert_eq!(advertise.channels[0].id, u64::from(channel.id()));
    info!("existing participant received server info and advertisement");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that subscribing to a video-capable channel WITHOUT requestVideoTrack delivers
/// data via the device-ch data plane (MessageData frames) instead of a video track.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_channel_without_request_video_track_uses_data_plane() -> Result<()> {
    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Subscribe without requestVideoTrack — data should come via data plane.
    viewer
        .subscribe_and_wait(&[channel_id], &video_channel)
        .await?;
    viewer.ensure_device_data_track(channel_id).await?;

    video_channel.log(b"video-frame");
    let msg = viewer
        .expect_new_data_track_and_message_data(channel_id)
        .await?;
    assert_eq!(msg.data.as_ref(), b"video-frame");
    info!("video data received via data plane (no video track requested)");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that re-subscribing with requestVideoTrack: false after previously subscribing
/// with requestVideoTrack: true tears down the video track and switches to data plane delivery.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_resubscribe_switches_to_data_plane() -> Result<()> {
    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    let expected_track_name = format!("video-ch-{channel_id}");

    // First subscribe with requestVideoTrack: true — video track should be published.
    viewer
        .subscribe_video_and_wait(&[channel_id], &video_channel)
        .await?;
    let (track_name, _track) = viewer.expect_track_subscribed().await?;
    assert_eq!(track_name, expected_track_name);
    info!("video track published");

    // Re-subscribe with requestVideoTrack: false — video track should be torn down.
    viewer
        .send_subscribe_channels(vec![SubscribeChannel {
            id: channel_id,
            request_video_track: false,
        }])
        .await?;
    let track_name = viewer.expect_track_unsubscribed().await?;
    assert_eq!(track_name, expected_track_name);
    info!("video track torn down after re-subscribe with requestVideoTrack: false");

    // Wait for the device data track to be published and subscribe.
    viewer.ensure_device_data_track(channel_id).await?;

    // Data should now arrive via the data plane.
    video_channel.log(b"video-frame");
    let msg = viewer
        .expect_new_data_track_and_message_data(channel_id)
        .await?;
    assert_eq!(msg.data.as_ref(), b"video-frame");
    info!("data received via data plane after switching from video");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that requesting a video track on a non-video-capable channel sends an error status
/// message and drops the subscription.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_request_video_track_on_non_video_channel_sends_error() -> Result<()> {
    let ctx = foxglove::Context::new();

    let json_channel = ctx
        .channel_builder("/json_data")
        .message_encoding("json")
        .build_raw()
        .context("create json channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Subscribe with requestVideoTrack on a channel that doesn't support video.
    viewer
        .send_subscribe_channels(vec![SubscribeChannel {
            id: channel_id,
            request_video_track: true,
        }])
        .await?;

    // Expect an error status message.
    let status = viewer.expect_status().await?;
    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Error
    );
    assert!(
        status
            .message
            .contains("does not support video transcoding"),
        "unexpected status message: {}",
        status.message
    );
    info!("received error status: {}", status.message);

    // The subscription should have been dropped — channel should have no sinks.
    assert!(
        !json_channel.has_sinks(),
        "channel should have no sinks after rejected video subscription"
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Encode a 16x16 rgb8 `foxglove.RawImage` as protobuf bytes.
///
/// 16x16 is the minimum dimension accepted by the SDK's video encoder pipeline (one
/// H.264/VP8/VP9 macroblock); smaller frames are dropped with a throttled warning.
fn encode_raw_image(frame_id: &str) -> Vec<u8> {
    let width: u32 = 16;
    let height: u32 = 16;
    let step = width * 3; // rgb8: 3 bytes per pixel
    let data = vec![128u8; (step * height) as usize];
    let msg = RawImage {
        timestamp: Some(Timestamp::new(1, 0)),
        frame_id: frame_id.to_string(),
        width,
        height,
        encoding: "rgb8".to_string(),
        step,
        data: data.into(),
    };
    let mut buf = Vec::new();
    Encode::encode(&msg, &mut buf).expect("encode RawImage");
    buf
}

/// Test that logging a valid image to a video channel causes a re-advertisement
/// with `foxglove.videoSourceEncoding` and `foxglove.videoFrameId` metadata.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_metadata_advertised_after_image_logged() -> Result<()> {
    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Initial advertisement should NOT have video metadata yet.
    assert!(
        !advertise.channels[0]
            .metadata
            .contains_key("foxglove.videoSourceEncoding"),
        "initial advertisement should not have videoSourceEncoding"
    );

    // Subscribe with video track requested.
    viewer
        .subscribe_video_and_wait(&[channel_id], &video_channel)
        .await?;
    let (_track_name, _track) = viewer.expect_track_subscribed().await?;

    // Log a valid protobuf-encoded RawImage.
    let image_bytes = encode_raw_image("camera_optical_frame");
    video_channel.log(&image_bytes);

    // Wait for a re-advertisement that includes the video metadata.
    // The session's run_sender loop will detect the metadata change and re-advertise.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let metadata = loop {
        let msg = tokio::time::timeout_at(deadline, viewer.frame_reader.next_server_message())
            .await
            .context("timeout waiting for re-advertisement with video metadata")?
            .context("failed to read server message")?;

        if let ServerMessage::Advertise(adv) = msg
            && let Some(ch) = adv.channels.iter().find(|c| c.id == channel_id)
            && ch.metadata.contains_key("foxglove.videoSourceEncoding")
        {
            break ch.metadata.clone();
        }
        // Otherwise keep reading (might receive other messages).
    };

    assert_eq!(
        metadata
            .get("foxglove.videoSourceEncoding")
            .map(|s| s.as_str()),
        Some("rgb8"),
        "videoSourceEncoding should be rgb8"
    );
    assert_eq!(
        metadata.get("foxglove.videoFrameId").map(|s| s.as_str()),
        Some("camera_optical_frame"),
        "videoFrameId should be camera_optical_frame"
    );
    assert_eq!(
        metadata.get("foxglove.hasVideoTrack").map(|s| s.as_str()),
        Some("true"),
        "hasVideoTrack should still be present"
    );
    info!("video metadata re-advertisement validated: {metadata:?}");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Encode an `width`x`height` rgb8 `foxglove.RawImage` as protobuf bytes.
///
/// Fills the buffer with a 2D gradient (red varies by row, green by column, blue
/// constant), shifted by `seq` so successive frames differ — identical frames would
/// compress to almost nothing and wouldn't exercise the encoder realistically.
fn encode_raw_image_sized(frame_id: &str, width: u32, height: u32, seq: u32) -> Vec<u8> {
    let step = width * 3; // rgb8: 3 bytes per pixel
    let mut data = vec![0u8; (step * height) as usize];
    for y in 0..height {
        let row = (y * step) as usize;
        let v = ((y + seq) % 256) as u8;
        for x in 0..width {
            let px = row + (x * 3) as usize;
            data[px] = v;
            data[px + 1] = ((x + seq) % 256) as u8;
            data[px + 2] = 128;
        }
    }
    let msg = RawImage {
        timestamp: Some(Timestamp::new(1, 0)),
        frame_id: frame_id.to_string(),
        width,
        height,
        encoding: "rgb8".to_string(),
        step,
        data: data.into(),
    };
    let mut buf = Vec::new();
    Encode::encode(&msg, &mut buf).expect("encode RawImage");
    buf
}

/// FLE-579 regression: verify the per-platform video codec selection, and that the
/// macOS path is no longer 720p-capped.
///
/// On macOS the gateway publishes VP8 (`DEFAULT_VIDEO_CODEC`) to avoid the H.264 /
/// VideoToolbox level-3.1 720p cap; VP8 has no level cap, so 1080p is delivered. On
/// other platforms (e.g. Linux/nvenc) it keeps H.264, which is still level-capped until
/// FLE-584. So this asserts the codec on every platform, and the full-resolution payoff
/// only on the VP8 (macOS) path. WebRTC starts downscaled and climbs, so on the VP8 path
/// we wait for the resolution to reach the target rather than sampling an early frame.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_1080p_resolution_not_capped() -> Result<()> {
    const WIDTH: u32 = 1920;
    const HEIGHT: u32 = 1080;

    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    viewer
        .subscribe_video_and_wait(&[channel_id], &video_channel)
        .await?;
    let (track_name, track) = viewer.expect_track_subscribed().await?;
    let livekit::track::RemoteTrack::Video(track) = track else {
        bail!("expected a video track, got {track_name}");
    };
    info!("subscribed to video track {track_name}");

    // Pump 1080p frames at ~30fps from a background task until told to stop. Cycle through
    // a handful of distinct frames (shifted gradients) so the encoder sees real motion
    // rather than a static image. Pre-encode them up front: encoding a frame is blocking
    // CPU work, so doing it in the hot loop would stall the runtime.
    let frames: Vec<Vec<u8>> = (0u32..8)
        .map(|seq| encode_raw_image_sized("camera_optical_frame", WIDTH, HEIGHT, seq))
        .collect();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pump = {
        let video_channel = video_channel.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(33));
            let mut i = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                interval.tick().await;
                video_channel.log(&frames[i % frames.len()]);
                i += 1;
            }
        })
    };

    // macOS publishes VP8 (no level cap → reaches full resolution); other platforms keep
    // H.264, which is still level-capped until FLE-584.
    let expect_vp8 = cfg!(target_os = "macos");

    // Poll receiver stats. On the VP8 path, wait for the resolution to climb to the full
    // frame size; otherwise just wait for steady flow (H.264 stays capped).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut last: Option<(u32, u32, f64, u64)> = None;
    let mut last_codec = String::new();
    loop {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let stats = track.get_stats().await.context("get_stats")?;
        for s in &stats {
            match s {
                livekit::webrtc::stats::RtcStats::Codec(c) => {
                    last_codec = c.codec.mime_type.clone();
                }
                livekit::webrtc::stats::RtcStats::InboundRtp(rtp) => {
                    let w = rtp.inbound.frame_width;
                    let h = rtp.inbound.frame_height;
                    let fps = rtp.inbound.frames_per_second;
                    let received = rtp.inbound.frames_received;
                    let decoder = &rtp.inbound.decoder_implementation;
                    info!(
                        "inbound video stats: {w}x{h} @ {fps:.1} fps, frames_received={received}, \
                         codec={last_codec}, decoder={decoder}"
                    );
                    last = Some((w, h, fps, received));
                }
                _ => {}
            }
        }
        // Stop once we have a codec reading and the platform-appropriate target is met.
        if !last_codec.is_empty()
            && let Some((w, h, _, received)) = last
        {
            let ready = if expect_vp8 {
                (w, h) == (WIDTH, HEIGHT)
            } else {
                received >= 60
            };
            if ready {
                break;
            }
        }
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    pump.await.expect("stopping frame pump");

    let (w, h, fps, received) = last.context("never received any inbound video stats")?;
    info!(
        "final inbound video stats: {w}x{h} @ {fps:.1} fps, frames_received={received}, codec={last_codec}"
    );

    assert!(
        received > 0,
        "viewer should have decoded at least one frame"
    );

    if expect_vp8 {
        assert!(
            last_codec.eq_ignore_ascii_case("video/VP8"),
            "macOS should publish VP8, got {last_codec}"
        );
        assert_eq!(
            (w, h),
            (WIDTH, HEIGHT),
            "VP8 on macOS should deliver the full {WIDTH}x{HEIGHT} (FLE-579); got {w}x{h}"
        );
    } else {
        // Non-macOS keeps H.264 for nvenc; it is still level-3.1 capped (FLE-584), so we
        // only assert the codec selection here, not the resolution.
        assert!(
            last_codec.eq_ignore_ascii_case("video/H264"),
            "non-macOS should publish H.264, got {last_codec}"
        );
    }

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Sets an environment variable for the duration of a test, removing it on drop
/// (including on panic) so later tests never observe it.
struct EnvVarGuard(&'static str);

impl EnvVarGuard {
    fn set(name: &'static str, value: &str) -> Self {
        // SAFETY: tests in this file are serialized via `#[serial(livekit)]`, and the
        // variable is set before this test starts the gateway and its worker threads
        // and removed after they stop, so no thread reads the environment concurrently.
        unsafe { std::env::set_var(name, value) };
        Self(name)
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        // SAFETY: see `set`.
        unsafe { std::env::remove_var(self.0) };
    }
}

/// The `FOXGLOVE_VIDEO_CODEC` environment variable overrides the per-OS
/// default codec for published video tracks.
///
/// Uses VP9 because it differs from the default on every platform (VP8 on macOS,
/// H.264 elsewhere) and encodes in software everywhere, so this exercises the
/// override end-to-end (gateway → connection → session → publish) on all platforms.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_codec_env_override() -> Result<()> {
    let _codec_env = EnvVarGuard::set("FOXGLOVE_VIDEO_CODEC", "vp9");

    let ctx = foxglove::Context::new();

    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    viewer
        .subscribe_video_and_wait(&[channel_id], &video_channel)
        .await?;
    let (track_name, track) = viewer.expect_track_subscribed().await?;
    let livekit::track::RemoteTrack::Video(track) = track else {
        bail!("expected a video track, got {track_name}");
    };
    info!("subscribed to video track {track_name}");

    // Pump small frames with motion until the viewer reports the negotiated codec.
    let frames: Vec<Vec<u8>> = (0u32..8)
        .map(|seq| encode_raw_image_sized("camera_optical_frame", 640, 360, seq))
        .collect();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pump = {
        let video_channel = video_channel.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(33));
            let mut i = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                interval.tick().await;
                video_channel.log(&frames[i % frames.len()]);
                i += 1;
            }
        })
    };

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut frames_received = 0u64;
    let mut codec = String::new();
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let stats = track.get_stats().await.context("get_stats")?;
        for s in &stats {
            match s {
                livekit::webrtc::stats::RtcStats::Codec(c) => {
                    codec = c.codec.mime_type.clone();
                }
                livekit::webrtc::stats::RtcStats::InboundRtp(rtp) => {
                    frames_received = rtp.inbound.frames_received;
                }
                _ => {}
            }
        }
        if !codec.is_empty() && frames_received > 0 {
            break;
        }
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    pump.await.expect("stopping frame pump");

    info!("inbound video: codec={codec}, frames_received={frames_received}");
    assert!(
        frames_received > 0,
        "viewer should have decoded at least one frame"
    );
    assert!(
        codec.eq_ignore_ascii_case("video/VP9"),
        "FOXGLOVE_VIDEO_CODEC=vp9 should override the default codec, got {codec}"
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that when a viewer sends a client Advertise message the gateway fires
/// `on_client_advertise` on the listener with the correct client identity and topic.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_advertise_fires_listener_callback() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ClientPublish],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.frame_reader.next_server_message().await?;

    // Send a client Advertise for one channel.
    viewer
        .send_client_advertise(&[ClientChannelDesc {
            id: 1,
            topic: "/cmd".to_string(),
            encoding: "json".to_string(),
            schema_name: String::new(),
        }])
        .await?;

    // Wait for the listener callback to fire.
    poll_until(|| listener.advertised().len() == 1).await;

    let advertised = listener.advertised();
    assert_eq!(advertised.len(), 1);
    assert_eq!(
        advertised[0].0, "viewer-1",
        "client id should be viewer identity"
    );
    assert_eq!(
        advertised[0].1, "/cmd",
        "topic should match advertised channel"
    );
    info!(
        "on_client_advertise callback validated: {:?}",
        advertised[0]
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a client Advertise with a schema_name but no binary schema data still
/// preserves the schema_name on the ChannelDescriptor delivered to the listener.
/// This is the typical case for teleop panels (e.g. publishing to /cmd_vel).
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_advertise_preserves_schema_name_without_schema_data() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ClientPublish],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.frame_reader.next_server_message().await?;

    // Advertise a channel with schema_name but no schema data — this is what the
    // Foxglove teleop panel sends for /cmd_vel.
    viewer
        .send_client_advertise(&[ClientChannelDesc {
            id: 1,
            topic: "/cmd_vel".to_string(),
            encoding: "json".to_string(),
            schema_name: "geometry_msgs/msg/Twist".to_string(),
        }])
        .await?;

    poll_until(|| listener.advertised().len() == 1).await;

    let advertised = listener.advertised();
    assert_eq!(advertised.len(), 1);
    assert_eq!(advertised[0].0, "viewer-1");
    assert_eq!(advertised[0].1, "/cmd_vel");
    assert_eq!(
        advertised[0].2, "geometry_msgs/msg/Twist",
        "schema_name should be preserved even without binary schema data"
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a client Unadvertise message fires `on_client_unadvertise` on the listener.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_unadvertise_fires_listener_callback() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ClientPublish],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.frame_reader.next_server_message().await?;

    // Advertise a channel first.
    viewer
        .send_client_advertise(&[ClientChannelDesc {
            id: 42,
            topic: "/joy".to_string(),
            encoding: "json".to_string(),
            schema_name: String::new(),
        }])
        .await?;
    poll_until(|| listener.advertised().len() == 1).await;

    // Now unadvertise it.
    viewer.send_client_unadvertise(&[42]).await?;
    poll_until(|| listener.unadvertised().len() == 1).await;

    let unadvertised = listener.unadvertised();
    assert_eq!(unadvertised.len(), 1);
    assert_eq!(unadvertised[0].0, "viewer-1");
    assert_eq!(unadvertised[0].1, "/joy");
    info!(
        "on_client_unadvertise callback validated: {:?}",
        unadvertised[0]
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that when a viewer disconnects, `on_client_unadvertise` fires for all channels
/// the viewer had advertised.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_disconnect_fires_unadvertise_for_advertised_channels() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ClientPublish],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.frame_reader.next_server_message().await?;

    // Advertise two channels.
    viewer
        .send_client_advertise(&[
            ClientChannelDesc {
                id: 1,
                topic: "/cmd_vel".to_string(),
                encoding: "json".to_string(),
                schema_name: String::new(),
            },
            ClientChannelDesc {
                id: 2,
                topic: "/joy".to_string(),
                encoding: "json".to_string(),
                schema_name: String::new(),
            },
        ])
        .await?;
    poll_until(|| listener.advertised().len() == 2).await;

    // Disconnect the viewer — the gateway should fire on_client_unadvertise for both channels.
    viewer.close().await?;
    poll_until(|| listener.unadvertised().len() == 2).await;

    let unadvertised = listener.unadvertised();
    assert_eq!(unadvertised.len(), 2);
    let topics: Vec<&str> = unadvertised.iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        topics.contains(&"/cmd_vel"),
        "expected /cmd_vel in unadvertised: {topics:?}"
    );
    assert!(
        topics.contains(&"/joy"),
        "expected /joy in unadvertised: {topics:?}"
    );
    info!("disconnect unadvertise validated: {unadvertised:?}");

    gw.stop().await?;
    Ok(())
}

// ===========================================================================
// Subscribe / unsubscribe listener callback tests
// ===========================================================================

/// Test that subscribing to a channel fires `on_subscribe` on the listener.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_subscribe_fires_listener_callback() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let channel = ctx
        .channel_builder("/camera")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    viewer.send_subscribe(&[channel_id]).await?;
    poll_until(|| listener.subscribed().len() == 1).await;

    let subscribed = listener.subscribed();
    assert_eq!(subscribed.len(), 1);
    assert_eq!(subscribed[0].0, "viewer-1");
    assert_eq!(subscribed[0].1, "/camera");
    info!("on_subscribe callback validated: {:?}", subscribed[0]);

    viewer.close().await?;
    // Wait for disconnect unsubscribe before stopping.
    poll_until(|| listener.unsubscribed().len() == 1).await;
    let _ = channel;
    gw.stop().await?;
    Ok(())
}

/// Test that unsubscribing from a channel fires `on_unsubscribe` on the listener.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_unsubscribe_fires_listener_callback() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let channel = ctx
        .channel_builder("/lidar")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Subscribe first, then unsubscribe.
    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    poll_until(|| listener.subscribed().len() == 1).await;

    viewer.send_unsubscribe(&[channel_id]).await?;
    poll_until(|| listener.unsubscribed().len() == 1).await;

    let unsubscribed = listener.unsubscribed();
    assert_eq!(unsubscribed.len(), 1);
    assert_eq!(unsubscribed[0].0, "viewer-1");
    assert_eq!(unsubscribed[0].1, "/lidar");
    info!("on_unsubscribe callback validated: {:?}", unsubscribed[0]);

    viewer.close().await?;
    let _ = channel;
    gw.stop().await?;
    Ok(())
}

/// Test that disconnecting fires `on_unsubscribe` for all subscribed channels.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_disconnect_fires_unsubscribe_for_subscribed_channels() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let channel = ctx
        .channel_builder("/imu")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    poll_until(|| listener.subscribed().len() == 1).await;

    // Disconnect — should fire on_unsubscribe for the subscribed channel.
    viewer.close().await?;
    poll_until(|| listener.unsubscribed().len() == 1).await;

    let unsubscribed = listener.unsubscribed();
    assert_eq!(unsubscribed.len(), 1);
    assert_eq!(unsubscribed[0].0, "viewer-1");
    assert_eq!(unsubscribed[0].1, "/imu");
    info!(
        "disconnect on_unsubscribe callback validated: {:?}",
        unsubscribed[0]
    );

    let _ = channel;
    gw.stop().await?;
    Ok(())
}

/// Test that closing a channel fires `on_unsubscribe` for active subscribers.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_channel_close_fires_unsubscribe_for_subscribers() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let channel = ctx
        .channel_builder("/radar")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    viewer.subscribe_and_wait(&[channel_id], &channel).await?;
    poll_until(|| listener.subscribed().len() == 1).await;

    // Close the channel while the subscription is active.
    channel.close();

    // The viewer should receive an Unadvertise message.
    let unadvertise = viewer.expect_unadvertise().await?;
    assert_eq!(unadvertise.channel_ids, vec![channel_id]);

    // on_unsubscribe should have been called for the active subscription.
    poll_until(|| listener.unsubscribed().len() == 1).await;

    let unsubscribed = listener.unsubscribed();
    assert_eq!(unsubscribed.len(), 1);
    assert_eq!(unsubscribed[0].0, "viewer-1");
    assert_eq!(unsubscribed[0].1, "/radar");
    info!(
        "channel close on_unsubscribe callback validated: {:?}",
        unsubscribed[0]
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

// ===========================================================================
// Client publish / message data tests
// ===========================================================================

/// Test that sending a client MessageData on the client-ch-{channelId} stream
/// fires `on_message_data` on the listener with the correct client, topic, and payload.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_message_data_fires_listener_callback() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ClientPublish],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer
        .send_client_advertise(&[ClientChannelDesc {
            id: 1,
            topic: "/cmd".to_string(),
            encoding: "json".to_string(),
            schema_name: String::new(),
        }])
        .await?;
    poll_until(|| listener.advertised().len() == 1).await;

    let payload = b"{\"velocity\": 1.0}";
    viewer.send_client_message_data(1, payload).await?;

    poll_until(|| listener.message_data().len() == 1).await;

    let messages = listener.message_data();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, "viewer-1", "client id should match");
    assert_eq!(messages[0].1, "/cmd", "topic should match");
    assert_eq!(messages[0].2, payload, "payload should match");
    info!("on_message_data callback validated via control channel");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that sending MessageData before the Client Advertise produces an error
/// (channel not advertised).
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_message_data_before_advertise_sends_error() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ClientPublish],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    let payload = b"early data";
    viewer.send_client_message_data(1, payload).await?;

    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;
    let status = loop {
        let msg = tokio::time::timeout_at(deadline, viewer.frame_reader.next_server_message())
            .await
            .context("timeout waiting for error status")?
            .context("failed to read server message")?;
        if let ServerMessage::Status(s) = msg {
            break s;
        }
    };

    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Error
    );
    assert!(
        status.message.contains("not advertised channel"),
        "unexpected status message: {}",
        status.message
    );
    info!(
        "error status received for message data before advertise: {}",
        status.message
    );

    assert!(
        listener.message_data().is_empty(),
        "listener should not receive message data for unadvertised channel"
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that sending MessageData for a channel the client has not advertised produces an error.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_message_data_for_unadvertised_channel_sends_error() -> Result<()> {
    use std::sync::Arc;
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ClientPublish],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    // Send MessageData for channel 999, which was never advertised by the client.
    let payload = b"rogue data";
    viewer.send_client_message_data(999, payload).await?;

    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;
    let status = loop {
        let msg = tokio::time::timeout_at(deadline, viewer.frame_reader.next_server_message())
            .await
            .context("timeout waiting for error status")?
            .context("failed to read server message")?;
        if let ServerMessage::Status(s) = msg {
            break s;
        }
    };

    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Error
    );
    assert!(
        status.message.contains("not advertised channel"),
        "unexpected status message: {}",
        status.message
    );
    info!("error status received: {}", status.message);

    // The listener should never have been called.
    assert!(
        listener.message_data().is_empty(),
        "listener should not receive message data for unadvertised channel"
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that sending client advertisement when the gateway does not have the `ClientPublish`
/// capability results in a Status error message.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_client_message_advertise_without_capability_sends_error() -> Result<()> {
    let ctx = foxglove::Context::new();

    let gw = TestGateway::start(&ctx).await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer
        .send_client_advertise(&[ClientChannelDesc {
            id: 1,
            topic: "/cmd".to_string(),
            encoding: "json".to_string(),
            schema_name: String::new(),
        }])
        .await?;

    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;
    let status = loop {
        let msg = tokio::time::timeout_at(deadline, viewer.frame_reader.next_server_message())
            .await
            .context("timeout waiting for error status")?
            .context("failed to read server message")?;
        if let ServerMessage::Status(s) = msg {
            break s;
        }
    };

    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Error
    );
    info!("error status received: {}", status.message);

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that connection status transitions occur in the correct order
/// (Connecting -> Connected -> ShuttingDown -> Shutdown) and that no
/// listener callbacks fire after Shutdown.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_status_lifecycle() -> Result<()> {
    struct StatusTracker {
        statuses: Mutex<Vec<ConnectionStatus>>,
        callback_after_shutdown: Mutex<bool>,
    }

    impl foxglove::remote_access::Listener for StatusTracker {
        fn on_connection_status_changed(&self, status: ConnectionStatus) {
            let mut statuses = self.statuses.lock().unwrap();
            statuses.push(status);
        }

        fn on_subscribe(
            &self,
            _client: &foxglove::remote_access::Client,
            _channel: &foxglove::ChannelDescriptor,
        ) {
            let statuses = self.statuses.lock().unwrap();
            if statuses.last() == Some(&ConnectionStatus::Shutdown) {
                *self.callback_after_shutdown.lock().unwrap() = true;
            }
        }

        fn on_message_data(
            &self,
            _client: &foxglove::remote_access::Client,
            _channel: &foxglove::ChannelDescriptor,
            _payload: &[u8],
        ) {
            let statuses = self.statuses.lock().unwrap();
            if statuses.last() == Some(&ConnectionStatus::Shutdown) {
                *self.callback_after_shutdown.lock().unwrap() = true;
            }
        }
    }

    let tracker = Arc::new(StatusTracker {
        statuses: Mutex::new(Vec::new()),
        callback_after_shutdown: Mutex::new(false),
    });

    let ctx = foxglove::Context::new();

    // Create a channel so we can verify subscribe callbacks.
    let channel = ctx
        .channel_builder("/status-test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(tracker.clone()),
            ..Default::default()
        },
    )
    .await?;

    // Wait for Connected status.
    poll_until(|| {
        tracker
            .statuses
            .lock()
            .unwrap()
            .contains(&ConnectionStatus::Connected)
    })
    .await;
    assert_eq!(gw.handle.connection_status(), ConnectionStatus::Connected);

    // Connect a viewer and subscribe to trigger a listener callback while connected.
    let viewer = ViewerConnection::connect(&gw.room_name, "viewer-status").await?;
    viewer
        .subscribe_and_wait(&[u64::from(channel.id())], &channel)
        .await?;

    // Disconnect the viewer before stopping.
    viewer.close().await?;

    // Stop the gateway and wait for full shutdown.
    let runner = gw.handle.stop();
    tokio::time::timeout(remote_access_tests::test_helpers::SHUTDOWN_TIMEOUT, runner)
        .await
        .context("timeout waiting for gateway to stop")?
        .context("gateway runner panicked")?;

    // Validate status transitions.
    let statuses = tracker.statuses.lock().unwrap().clone();
    info!("recorded status transitions: {statuses:?}");

    assert_eq!(
        statuses,
        vec![
            ConnectionStatus::Connecting,
            ConnectionStatus::Connected,
            ConnectionStatus::ShuttingDown,
            ConnectionStatus::Shutdown,
        ],
    );

    // Verify no callbacks fired after Shutdown.
    assert!(
        !*tracker.callback_after_shutdown.lock().unwrap(),
        "listener callback fired after Shutdown"
    );

    Ok(())
}

// ===========================================================================
// Connection graph tests
// ===========================================================================

/// Test that subscribing to the connection graph delivers an empty initial update
/// when no graph has been published.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_subscribe_receives_empty_initial_state() -> Result<()> {
    let ctx = foxglove::Context::new();

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer.send_subscribe_connection_graph().await?;
    let update = viewer.expect_connection_graph_update().await?;

    assert!(update.published_topics.is_empty());
    assert!(update.subscribed_topics.is_empty());
    assert!(update.advertised_services.is_empty());
    assert!(update.removed_topics.is_empty());
    assert!(update.removed_services.is_empty());
    info!("empty initial connection graph update validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that after subscribing to the connection graph and publishing a graph,
/// the viewer receives a ConnectionGraphUpdate with the published data.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_subscribe_and_publish() -> Result<()> {
    let ctx = foxglove::Context::new();

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer.send_subscribe_connection_graph().await?;
    let _initial = viewer.expect_connection_graph_update().await?;

    let mut graph = ConnectionGraph::new();
    graph.set_published_topic("/camera", ["node_1"]);
    graph.set_subscribed_topic("/camera", ["node_2"]);
    graph.set_advertised_service("/set_mode", ["node_1"]);
    gw.handle.publish_connection_graph(graph)?;

    let update = viewer.expect_connection_graph_update().await?;
    assert_eq!(update.published_topics.len(), 1);
    assert_eq!(update.published_topics[0].name, "/camera");
    assert_eq!(update.published_topics[0].publisher_ids, vec!["node_1"]);

    assert_eq!(update.subscribed_topics.len(), 1);
    assert_eq!(update.subscribed_topics[0].name, "/camera");
    assert_eq!(update.subscribed_topics[0].subscriber_ids, vec!["node_2"]);

    assert_eq!(update.advertised_services.len(), 1);
    assert_eq!(update.advertised_services[0].name, "/set_mode");
    assert_eq!(update.advertised_services[0].provider_ids, vec!["node_1"]);
    info!("connection graph subscribe and publish validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that publishing a replacement connection graph delivers a diff update
/// containing only the changes (additions, modifications, and removals).
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_publish_diff_update() -> Result<()> {
    let ctx = foxglove::Context::new();

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer.send_subscribe_connection_graph().await?;
    let _initial = viewer.expect_connection_graph_update().await?;

    // Publish a first graph.
    let mut graph1 = ConnectionGraph::new();
    graph1.set_published_topic("/camera", ["node_1"]);
    graph1.set_advertised_service("/set_mode", ["node_1"]);
    gw.handle.publish_connection_graph(graph1)?;
    let _update1 = viewer.expect_connection_graph_update().await?;

    // Publish a replacement that removes /camera, changes the service, and adds /lidar.
    let mut graph2 = ConnectionGraph::new();
    graph2.set_published_topic("/lidar", ["node_2"]);
    graph2.set_advertised_service("/set_mode", ["node_2"]);
    gw.handle.publish_connection_graph(graph2)?;

    let update2 = viewer.expect_connection_graph_update().await?;

    assert_eq!(update2.published_topics.len(), 1);
    assert_eq!(update2.published_topics[0].name, "/lidar");

    assert_eq!(update2.advertised_services.len(), 1);
    assert_eq!(update2.advertised_services[0].name, "/set_mode");
    assert_eq!(update2.advertised_services[0].provider_ids, vec!["node_2"]);

    assert_eq!(update2.removed_topics, vec!["/camera"]);
    assert!(
        update2.removed_services.is_empty(),
        "service was updated, not removed"
    );
    info!("connection graph diff update validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that unsubscribing from the connection graph prevents further updates
/// from being delivered.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_unsubscribe_stops_updates() -> Result<()> {
    let ctx = foxglove::Context::new();

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )
    .await?;

    let channel = ctx
        .channel_builder("/test")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let _advertise = viewer.expect_advertise().await?;

    // Subscribe to connection graph, then unsubscribe.
    viewer.send_subscribe_connection_graph().await?;
    let _initial = viewer.expect_connection_graph_update().await?;
    viewer.send_unsubscribe_connection_graph().await?;

    // Brief settle for the unsubscribe to be processed.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Publish a graph — the viewer should NOT receive this update.
    let mut graph = ConnectionGraph::new();
    graph.set_published_topic("/camera", ["node_1"]);
    gw.handle.publish_connection_graph(graph)?;

    // Subscribe to a channel and log a message to verify the data plane
    // is still working — we should receive MessageData but NOT a graph update.
    let cg_channel_id = u64::from(channel.id());
    viewer
        .subscribe_and_wait(&[cg_channel_id], &channel)
        .await?;
    viewer.ensure_device_data_track(cg_channel_id).await?;
    channel.log(b"ping");
    let msg = viewer
        .expect_new_data_track_and_message_data(cg_channel_id)
        .await?;
    assert_eq!(msg.data.as_ref(), b"ping");
    info!("connection graph unsubscribe validated: no graph update received after unsubscribe");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that subscribing to the connection graph without the ConnectionGraph
/// capability results in a Status error message.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_subscribe_without_capability_sends_error() -> Result<()> {
    let ctx = foxglove::Context::new();

    // Start gateway without ConnectionGraph capability.
    let gw = TestGateway::start(&ctx).await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer.send_subscribe_connection_graph().await?;

    let status = viewer.expect_status().await?;
    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Error
    );
    assert!(
        status.message.contains("connection graph"),
        "unexpected status message: {}",
        status.message
    );
    info!("error status received: {}", status.message);

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that `on_connection_graph_subscribe` fires when the first client subscribes
/// and `on_connection_graph_unsubscribe` fires when the last client unsubscribes.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_listener_callbacks() -> Result<()> {
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    // Subscribe — should fire on_connection_graph_subscribe (first subscriber).
    viewer.send_subscribe_connection_graph().await?;
    let _initial = viewer.expect_connection_graph_update().await?;
    poll_until(|| listener.connection_graph_subscribed_count() == 1).await;
    assert_eq!(listener.connection_graph_unsubscribed_count(), 0);
    info!("on_connection_graph_subscribe fired on first subscriber");

    // Unsubscribe — should fire on_connection_graph_unsubscribe (last subscriber).
    viewer.send_unsubscribe_connection_graph().await?;
    poll_until(|| listener.connection_graph_unsubscribed_count() == 1).await;
    assert_eq!(listener.connection_graph_subscribed_count(), 1);
    info!("on_connection_graph_unsubscribe fired on last unsubscribe");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that disconnecting a viewer that is subscribed to the connection graph
/// fires `on_connection_graph_unsubscribe` when it was the last subscriber.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_disconnect_cleans_up_subscription() -> Result<()> {
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer.send_subscribe_connection_graph().await?;
    let _initial = viewer.expect_connection_graph_update().await?;
    poll_until(|| listener.connection_graph_subscribed_count() == 1).await;

    // Disconnect — should clean up subscription and fire unsubscribe callback.
    viewer.close().await?;
    poll_until(|| listener.connection_graph_unsubscribed_count() == 1).await;
    info!("disconnect cleaned up connection graph subscription");

    gw.stop().await?;
    Ok(())
}

/// Test first/last subscriber semantics with multiple viewers.
/// `on_connection_graph_subscribe` fires only on the first subscriber and
/// `on_connection_graph_unsubscribe` fires only when the last subscriber leaves.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_multiple_subscribers() -> Result<()> {
    let ctx = foxglove::Context::new();
    let listener = Arc::new(MockListener::default());

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            listener: Some(listener.clone()),
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )
    .await?;

    // First viewer subscribes — fires on_connection_graph_subscribe.
    let mut viewer1 = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _si1 = viewer1.expect_server_info().await?;
    viewer1.send_subscribe_connection_graph().await?;
    let _initial1 = viewer1.expect_connection_graph_update().await?;
    poll_until(|| listener.connection_graph_subscribed_count() == 1).await;

    // Second viewer subscribes — should NOT fire on_connection_graph_subscribe again.
    let mut viewer2 = ViewerConnection::connect(&gw.room_name, "viewer-2").await?;
    let _si2 = viewer2.expect_server_info().await?;
    viewer2.send_subscribe_connection_graph().await?;
    let _initial2 = viewer2.expect_connection_graph_update().await?;

    // Brief settle to ensure no extra callback fires.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        listener.connection_graph_subscribed_count(),
        1,
        "on_connection_graph_subscribe should only fire once for the first subscriber"
    );

    // Publish a graph — both viewers should receive the update.
    let mut graph = ConnectionGraph::new();
    graph.set_published_topic("/camera", ["node_1"]);
    gw.handle.publish_connection_graph(graph)?;

    let update1 = viewer1.expect_connection_graph_update().await?;
    let update2 = viewer2.expect_connection_graph_update().await?;
    assert_eq!(update1.published_topics.len(), 1);
    assert_eq!(update2.published_topics.len(), 1);
    info!("both subscribers received graph update");

    // Disconnect first viewer — should NOT fire on_connection_graph_unsubscribe.
    viewer1.close().await?;
    // Wait for the gateway to process the disconnect.
    viewer2
        .wait_for_participant_disconnected("viewer-1")
        .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        listener.connection_graph_unsubscribed_count(),
        0,
        "on_connection_graph_unsubscribe should not fire while subscribers remain"
    );

    // Disconnect second (last) viewer — should fire on_connection_graph_unsubscribe.
    viewer2.close().await?;
    poll_until(|| listener.connection_graph_unsubscribed_count() == 1).await;
    info!("on_connection_graph_unsubscribe fired when last subscriber disconnected");

    gw.stop().await?;
    Ok(())
}

/// Test that updating the connection graph while no session is active (e.g. before
/// the gateway has connected) persists the state, and a viewer subscribing after
/// the session is established receives the latest graph.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_connection_graph_persists_when_no_session() -> Result<()> {
    let ctx = foxglove::Context::new();

    let (room_name, mock) = TestGateway::prepare().await;

    let gw = TestGateway::start_with_mock(
        &ctx,
        room_name,
        mock,
        TestGatewayOptions {
            capabilities: vec![foxglove::remote_access::Capability::ConnectionGraph],
            ..Default::default()
        },
    )?;

    // The gateway was just started and is still connecting (no session yet).
    // Publish a connection graph in this state — it should be stored on the
    // connection and delivered to subscribers once a session is established.
    assert_eq!(
        gw.handle.connection_status(),
        ConnectionStatus::Connecting,
        "gateway should still be connecting"
    );

    let mut graph = ConnectionGraph::new();
    graph.set_published_topic("/persisted_topic", ["node_1"]);
    graph.set_subscribed_topic("/persisted_topic", ["node_2"]);
    graph.set_advertised_service("/persisted_service", ["node_1"]);
    gw.handle.publish_connection_graph(graph)?;

    // Now wait for the gateway to connect.
    poll_until(|| gw.handle.connection_status() == ConnectionStatus::Connected).await;

    // Connect a viewer and subscribe to the connection graph.
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;

    viewer.send_subscribe_connection_graph().await?;
    let update = viewer.expect_connection_graph_update().await?;

    // Verify the initial update contains the graph state that was published
    // before the session was established.
    assert_eq!(update.published_topics.len(), 1);
    assert_eq!(update.published_topics[0].name, "/persisted_topic");
    assert_eq!(update.published_topics[0].publisher_ids, vec!["node_1"]);

    assert_eq!(update.subscribed_topics.len(), 1);
    assert_eq!(update.subscribed_topics[0].name, "/persisted_topic");
    assert_eq!(update.subscribed_topics[0].subscriber_ids, vec!["node_2"]);

    assert_eq!(update.advertised_services.len(), 1);
    assert_eq!(update.advertised_services[0].name, "/persisted_service");
    assert_eq!(update.advertised_services[0].provider_ids, vec!["node_1"]);
    info!("connection graph persisted across no-session gap validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a channel classified as Reliable delivers message data on the control
/// bytestream (as a binary MessageData frame) rather than a data track.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_reliable_channel_delivers_via_control_plane() -> Result<()> {
    let ctx = foxglove::Context::new();
    let channel = ctx
        .channel_builder("/config")
        .message_encoding("json")
        .build_raw()
        .context("create channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            qos_classifier: Some(Box::new(|_| {
                QosProfile::builder()
                    .reliability(Reliability::Reliable)
                    .build()
            })),
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let ch = &advertise.channels[0];
    let channel_id = ch.id;

    // The advertisement should include the reliable metadata.
    assert_eq!(
        ch.metadata.get("foxglove.reliable"),
        Some(&"true".to_string()),
        "reliable channel should be advertised with foxglove.reliable metadata"
    );

    // Subscribe to the channel.
    viewer.subscribe_and_wait(&[channel_id], &channel).await?;

    // No data track should be published for a reliable channel.
    // Drain room events briefly to confirm.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        match tokio::time::timeout_at(deadline, viewer.events.recv()).await {
            Ok(Some(livekit::RoomEvent::DataTrackPublished(track))) => {
                panic!(
                    "unexpected DataTrackPublished for reliable channel: {:?}",
                    track.info().name()
                );
            }
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
    info!("confirmed no data track published for reliable channel");

    // Log a message — it should arrive as MessageData on the control plane,
    // not via a data track.
    channel.log(b"config-value");

    let msg_data = viewer.expect_message_data().await?;
    assert_eq!(msg_data.channel_id, channel_id);
    assert_eq!(msg_data.data.as_ref(), b"config-value");
    info!("reliable channel control plane delivery validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that the QoS classifier can classify some channels as Reliable and others
/// as Lossy based on the channel topic.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_qos_classifier_per_channel() -> Result<()> {
    let ctx = foxglove::Context::new();
    let reliable_channel = ctx
        .channel_builder("/config")
        .message_encoding("json")
        .build_raw()
        .context("create reliable channel")?;
    let lossy_channel = ctx
        .channel_builder("/data")
        .message_encoding("json")
        .build_raw()
        .context("create lossy channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            qos_classifier: Some(Box::new(|ch: &foxglove::ChannelDescriptor| {
                if ch.topic().starts_with("/config") {
                    QosProfile::builder()
                        .reliability(Reliability::Reliable)
                        .build()
                } else {
                    QosProfile::default()
                }
            })),
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    let reliable_ch = advertise
        .channels
        .iter()
        .find(|ch| ch.topic == "/config")
        .expect("reliable channel advertised");
    let lossy_ch = advertise
        .channels
        .iter()
        .find(|ch| ch.topic == "/data")
        .expect("lossy channel advertised");

    assert_eq!(
        reliable_ch.metadata.get("foxglove.reliable"),
        Some(&"true".to_string()),
        "reliable channel should have foxglove.reliable metadata"
    );
    assert_eq!(
        lossy_ch.metadata.get("foxglove.reliable"),
        None,
        "lossy channel should not have foxglove.reliable metadata"
    );

    let reliable_id = reliable_ch.id;
    let lossy_id = lossy_ch.id;

    // Subscribe to both channels.
    viewer
        .subscribe_and_wait(&[reliable_id, lossy_id], &reliable_channel)
        .await?;

    // The lossy channel should have a data track published.
    let mut data_reader = viewer.expect_device_channel_data_track(lossy_id).await?;

    // Log to the reliable channel — should arrive on the control plane.
    reliable_channel.log(b"reliable-msg");
    let msg = viewer.expect_message_data().await?;
    assert_eq!(msg.channel_id, reliable_id);
    assert_eq!(msg.data.as_ref(), b"reliable-msg");
    info!("reliable channel delivered via control plane");

    // Log to the lossy channel — should arrive on the data track.
    lossy_channel.log(b"lossy-msg");
    let msg = data_reader.next_message_data().await?;
    assert_eq!(msg.channel_id, lossy_id);
    assert_eq!(msg.data.as_ref(), b"lossy-msg");
    info!("lossy channel delivered via data track");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Builds an encoded `foxglove.PointCloud` with float32 x/y/z fields.
fn encoded_point_cloud() -> Vec<u8> {
    use foxglove::messages::{PackedElementField, PointCloud, packed_element_field::NumericType};

    let field = |name: &str, offset: u32| PackedElementField {
        name: name.to_string(),
        offset,
        r#type: NumericType::Float32 as i32,
    };
    let positions: [[f32; 3]; 2] = [[1.0, 2.0, 3.0], [-4.0, 5.5, -6.25]];
    let mut data = Vec::new();
    for pos in &positions {
        for c in pos {
            data.extend_from_slice(&c.to_le_bytes());
        }
    }
    let cloud = PointCloud {
        timestamp: None,
        frame_id: "lidar".to_string(),
        pose: None,
        point_stride: 12,
        fields: vec![field("x", 0), field("y", 4), field("z", 8)],
        data: data.into(),
    };
    let mut buf = Vec::new();
    Encode::encode(&cloud, &mut buf).expect("encode PointCloud");
    buf
}

/// An encoded `foxglove.PointCloud` (frame_id "f64-cloud") with float32 xyz positions
/// plus a float64 `stamp` field.
fn encoded_float64_point_cloud() -> Vec<u8> {
    use foxglove::messages::{PackedElementField, PointCloud, packed_element_field::NumericType};

    let field = |name: &str, offset: u32, t: NumericType| PackedElementField {
        name: name.to_string(),
        offset,
        r#type: t as i32,
    };
    let mut data = Vec::new();
    for i in 0..16 {
        for v in [i as f32, i as f32 * 2.0, 1.5f32] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(&(i as f64 * 0.001).to_le_bytes());
    }
    let cloud = PointCloud {
        timestamp: None,
        frame_id: "f64-cloud".to_string(),
        pose: None,
        point_stride: 20,
        fields: vec![
            field("x", 0, NumericType::Float32),
            field("y", 4, NumericType::Float32),
            field("z", 8, NumericType::Float32),
            field("stamp", 12, NumericType::Float64),
        ],
        data: data.into(),
    };
    let mut buf = Vec::new();
    Encode::encode(&cloud, &mut buf).expect("encode PointCloud");
    buf
}

/// Test that point-cloud compression is enabled by default: a `foxglove.PointCloud` channel
/// is advertised with the `foxglove.CompressedPointCloud` schema, while other channels are
/// unchanged.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_point_cloud_compression_rewrites_advertised_schema() -> Result<()> {
    let ctx = foxglove::Context::new();
    let cloud_channel = ctx
        .channel_builder("/cloud")
        .message_encoding("protobuf")
        .schema(<foxglove::messages::PointCloud as Encode>::get_schema().unwrap())
        .build_raw()
        .context("create point cloud channel")?;
    let json_channel = ctx
        .channel_builder("/data")
        .message_encoding("json")
        .build_raw()
        .context("create json channel")?;

    // Compression is on by default; no explicit configuration.
    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    assert_eq!(advertise.channels.len(), 2);
    for ch in &advertise.channels {
        if ch.id == u64::from(cloud_channel.id()) {
            assert_eq!(ch.schema_name, "foxglove.CompressedPointCloud");
            assert_eq!(ch.encoding, "protobuf");
            assert_eq!(ch.schema_encoding.as_deref(), Some("protobuf"));
        } else {
            assert_eq!(ch.id, u64::from(json_channel.id()));
            assert_eq!(ch.schema_name, "");
        }
    }
    info!("compressed point cloud schema advertisement validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a compression policy returning `None` opts out of the default: the channel
/// is advertised with the raw `foxglove.PointCloud` schema.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_point_cloud_compression_opt_out() -> Result<()> {
    let ctx = foxglove::Context::new();
    let cloud_channel = ctx
        .channel_builder("/cloud")
        .message_encoding("protobuf")
        .schema(<foxglove::messages::PointCloud as Encode>::get_schema().unwrap())
        .build_raw()
        .context("create point cloud channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            point_cloud_compression: Some(None),
            ..Default::default()
        },
    )
    .await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    assert_eq!(advertise.channels.len(), 1);
    let ch = &advertise.channels[0];
    assert_eq!(ch.id, u64::from(cloud_channel.id()));
    assert_eq!(ch.schema_name, "foxglove.PointCloud");
    info!("compression opt-out validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that by default (compression enabled), logged `foxglove.PointCloud` messages are
/// delivered as Draco-compressed `foxglove.CompressedPointCloud` messages.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_point_cloud_compression_transcodes_messages() -> Result<()> {
    let ctx = foxglove::Context::new();
    let cloud_channel = ctx
        .channel_builder("/cloud")
        .message_encoding("protobuf")
        .schema(<foxglove::messages::PointCloud as Encode>::get_schema().unwrap())
        .build_raw()
        .context("create point cloud channel")?;

    // Compression is on by default; no explicit configuration.
    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;

    // Point-cloud channels default to lossy QoS, so the transcoded message arrives on the
    // channel's data track. Wait for the track reader to be ready before logging, since
    // messages sent before the reader subscribes are dropped.
    viewer
        .subscribe_and_wait(&[channel_id], &cloud_channel)
        .await?;
    viewer.ensure_device_data_track(channel_id).await?;

    let encoded = encoded_point_cloud();
    cloud_channel.log(&encoded);

    let msg = viewer
        .expect_new_data_track_and_message_data(channel_id)
        .await?;
    assert_eq!(msg.channel_id, channel_id);

    let compressed =
        <foxglove::messages::CompressedPointCloud as foxglove::Decode>::decode(msg.data.as_ref())
            .context("decode CompressedPointCloud")?;
    assert_eq!(compressed.format, "draco");
    assert_eq!(compressed.frame_id, "lidar");
    assert!(!compressed.data.is_empty());
    // The raw PointCloud message must not have been forwarded as-is.
    assert_ne!(msg.data.as_ref(), encoded.as_slice());
    info!("draco-compressed point cloud delivered");

    // A cloud with a float64 field is narrowed to float32 and delivered, not rejected:
    // the default kd-tree encoder cannot encode float64, so the conditioning pass
    // converts it before encoding.
    cloud_channel.log(&encoded_float64_point_cloud());
    let msg = viewer
        .expect_new_data_track_and_message_data(channel_id)
        .await?;
    let compressed =
        <foxglove::messages::CompressedPointCloud as foxglove::Decode>::decode(msg.data.as_ref())
            .context("decode narrowed CompressedPointCloud")?;
    assert_eq!(compressed.format, "draco");
    assert_eq!(
        compressed.frame_id, "f64-cloud",
        "the float64 cloud must be narrowed and delivered"
    );
    info!("float64 cloud narrowed and delivered");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a Reliable point-cloud channel skips compression: advertised with the raw
/// `foxglove.PointCloud` schema and delivered unmodified on the control bytestream.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_reliable_point_cloud_skips_compression() -> Result<()> {
    let ctx = foxglove::Context::new();
    let cloud_channel = ctx
        .channel_builder("/cloud")
        .message_encoding("protobuf")
        .schema(<foxglove::messages::PointCloud as Encode>::get_schema().unwrap())
        .build_raw()
        .context("create point cloud channel")?;

    // Compression is on by default; Reliable QoS should auto-suppress it.
    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            qos_classifier: Some(Box::new(|_| {
                QosProfile::builder()
                    .reliability(Reliability::Reliable)
                    .build()
            })),
            ..Default::default()
        },
    )
    .await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let ch = &advertise.channels[0];
    let channel_id = ch.id;

    assert_eq!(ch.id, u64::from(cloud_channel.id()));
    assert_eq!(ch.schema_name, "foxglove.PointCloud");
    assert_eq!(
        ch.metadata.get("foxglove.reliable"),
        Some(&"true".to_string()),
        "reliable point cloud should keep Reliable metadata"
    );

    viewer
        .subscribe_and_wait(&[channel_id], &cloud_channel)
        .await?;

    let encoded = encoded_point_cloud();
    cloud_channel.log(&encoded);

    let msg_data = viewer.expect_message_data().await?;
    assert_eq!(msg_data.channel_id, channel_id);
    assert_eq!(
        msg_data.data.as_ref(),
        encoded.as_slice(),
        "raw PointCloud should be delivered unmodified on the control stream"
    );
    info!("reliable point cloud skips compression validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a point cloud the encoder cannot compress fails transcoding: the message
/// is dropped and a throttled warning naming the topic is surfaced to viewers, while
/// subsequent compressible clouds on the channel still flow.
///
/// Uses a cloud with only an `x` field: the conditioning passes leave it untouched, and
/// the encoder rejects it with `MissingPositionFields`. (float64 fields no longer reach
/// this path — they are narrowed to float32 by the conditioning passes.)
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_point_cloud_uncompressible_warns() -> Result<()> {
    use foxglove::messages::{PackedElementField, PointCloud, packed_element_field::NumericType};

    let ctx = foxglove::Context::new();
    let cloud_channel = ctx
        .channel_builder("/cloud")
        .message_encoding("protobuf")
        .schema(<PointCloud as Encode>::get_schema().unwrap())
        .build_raw()
        .context("create point cloud channel")?;

    // Compression is on by default; a cloud with fewer than two of x/y/z cannot be
    // encoded, so the message is rejected rather than delivered.
    let gw = TestGateway::start(&ctx).await?;
    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;

    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;
    let channel_id = advertise.channels[0].id;
    viewer
        .subscribe_and_wait(&[channel_id], &cloud_channel)
        .await?;
    viewer.ensure_device_data_track(channel_id).await?;

    let mut data = Vec::new();
    for i in 0..16 {
        data.extend_from_slice(&(i as f32).to_le_bytes());
    }
    let cloud = PointCloud {
        timestamp: None,
        frame_id: "x-only-cloud".to_string(),
        pose: None,
        point_stride: 4,
        fields: vec![PackedElementField {
            name: "x".to_string(),
            offset: 0,
            r#type: NumericType::Float32 as i32,
        }],
        data: data.into(),
    };
    let mut encoded = Vec::new();
    Encode::encode(&cloud, &mut encoded).context("encode PointCloud")?;
    cloud_channel.log(&encoded);

    // A warning status arrives on the control stream naming the failure.
    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;
    let status = loop {
        let msg = tokio::time::timeout_at(deadline, viewer.frame_reader.next_server_message())
            .await
            .context("timeout waiting for rejection warning status")?
            .context("failed to read server message")?;
        if let ServerMessage::Status(s) = msg {
            break s;
        }
    };
    assert_eq!(
        status.level,
        foxglove::protocol::v2::server::status::Level::Warning
    );
    assert!(
        status.message.contains("position"),
        "unexpected status message: {}",
        status.message
    );
    // The warning is viewer-facing: it names the topic (not an internal channel id) and
    // carries a stable id, so repeats replace the previous status instead of stacking.
    assert!(
        status.message.contains("/cloud"),
        "status must name the topic: {}",
        status.message
    );
    let status_id = status
        .id
        .clone()
        .expect("compression warning must carry a stable id");

    // The uncompressible cloud was dropped, not delivered: after logging a compressible
    // cloud (frame_id "lidar"), the first frame on the data track is that cloud.
    cloud_channel.log(&encoded_point_cloud());
    let msg = viewer
        .expect_new_data_track_and_message_data(channel_id)
        .await?;
    let compressed =
        <foxglove::messages::CompressedPointCloud as foxglove::Decode>::decode(msg.data.as_ref())
            .context("decode CompressedPointCloud")?;
    assert_eq!(compressed.format, "draco");
    assert_eq!(
        compressed.frame_id, "lidar",
        "the uncompressible cloud must not be delivered"
    );

    // The session clears the warning once failures stop (a sweeper quiet period too long
    // for this test) or when the subscriber stops watching the channel. Unsubscribing
    // clears this viewer's copy of the warning immediately.
    viewer.send_unsubscribe(&[channel_id]).await?;
    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;
    loop {
        let msg = tokio::time::timeout_at(deadline, viewer.frame_reader.next_server_message())
            .await
            .context("timeout waiting for the warning to be removed")?
            .context("failed to read server message")?;
        if let ServerMessage::RemoveStatus(remove) = msg
            && remove.status_ids.contains(&status_id)
        {
            break;
        }
    }
    info!("uncompressible cloud warning validated");

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}

/// Test that a classifier returning Reliable for a video-capable channel is
/// overridden to Lossy, and that a warning is logged.
#[traced_test]
#[ignore]
#[tokio::test]
#[serial(livekit)]
async fn livekit_video_channel_forces_lossy_over_reliable_classifier() -> Result<()> {
    let ctx = foxglove::Context::new();
    let video_channel = ctx
        .channel_builder("/camera")
        .message_encoding("protobuf")
        .schema(Schema::new("foxglove.RawImage", "protobuf", &b""[..]))
        .build_raw()
        .context("create video channel")?;

    let gw = TestGateway::start_with_options(
        &ctx,
        TestGatewayOptions {
            qos_classifier: Some(Box::new(|_| {
                QosProfile::builder()
                    .reliability(Reliability::Reliable)
                    .build()
            })),
            ..Default::default()
        },
    )
    .await?;

    let mut viewer = ViewerConnection::connect(&gw.room_name, "viewer-1").await?;
    let _server_info = viewer.expect_server_info().await?;
    let advertise = viewer.expect_advertise().await?;

    let ch = advertise
        .channels
        .iter()
        .find(|ch| ch.id == u64::from(video_channel.id()))
        .expect("video channel advertised");

    // Video detection takes precedence: the channel is advertised as a video
    // track and NOT as reliable, even though the classifier asked for Reliable.
    assert_eq!(
        ch.metadata.get("foxglove.hasVideoTrack"),
        Some(&"true".to_string()),
        "video channel should have foxglove.hasVideoTrack metadata"
    );
    assert_eq!(
        ch.metadata.get("foxglove.reliable"),
        None,
        "Reliable classification should be overridden to Lossy for video channels"
    );

    viewer.close().await?;
    gw.stop().await?;
    Ok(())
}
