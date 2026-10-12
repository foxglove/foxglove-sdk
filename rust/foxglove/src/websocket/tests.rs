use assert_matches::assert_matches;
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::FutureExt;
use maplit::hashmap;
#[cfg(feature = "websocket-tls")]
use rcgen::{CertificateParams, Issuer, KeyPair};
use std::borrow::Cow;
use std::collections::HashMap;

use indexmap::IndexSet;
use std::sync::Mutex;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{self, Message, http::HeaderValue};
use tracing_test::traced_test;
use tungstenite::client::IntoClientRequest;

use super::ws_protocol::client::subscribe::Subscription;
use super::ws_protocol::client::{
    self, Advertise, FetchAsset, GetParameters, ServiceCallRequest, SetParameters, Subscribe,
    SubscribeConnectionGraph, SubscribeParameterUpdates, Unsubscribe, UnsubscribeConnectionGraph,
    UnsubscribeParameterUpdates,
};
use super::ws_protocol::server::connection_graph_update::{
    AdvertisedService, PublishedTopic, SubscribedTopic,
};
use super::ws_protocol::server::server_info::{
    Capability as ServerInfoCapability, SerializedTimestamp,
};
use super::ws_protocol::server::{
    ConnectionGraphUpdate, FetchAssetResponse, ParameterValues, ServerInfo, ServerMessage,
    ServiceCallFailure, ServiceCallResponse, Status, advertise_services,
};
use crate::library_version::get_library_identifier;
use crate::testutil::{
    RecordingGetBehavior, RecordingParameterHandler, RecordingServerListener, RecordingSetBehavior,
    assert_eventually,
};
use crate::testutil::{WebSocketClient, WebSocketClientError};
#[cfg(feature = "websocket-tls")]
use crate::websocket::TlsIdentity;
use crate::websocket::handshake::{SUBPROTOCOL_V1, SUBPROTOCOL_V1_1, Subprotocol};
use crate::websocket::server::{ServerOptions, create_server as do_create_server};
use crate::websocket::service::{CallId, Service, ServiceSchema};
use crate::websocket::{
    BlockingAssetHandlerFn, Capability, Client, ClientChannel, ClientChannelId, ClientId,
    ConnectionGraph, Parameter, Server,
};
use crate::websocket::{
    PlaybackCommand, PlaybackControlRequest, PlaybackState, PlaybackStatus, ServerListener,
};
use crate::{
    ChannelBuilder, ChannelDescriptor, Context, FoxgloveError, PartialMetadata, RawChannel, Schema,
    SinkChannelFilter,
};

macro_rules! expect_recv {
    ($client:expr, $variant:path) => {{
        let msg = $client.recv().await.expect("Failed to recv");
        match msg {
            $variant(m) => m,
            _ => panic!("Received unexpected message: {msg:?}"),
        }
    }};
}

macro_rules! expect_recv_close {
    ($client:expr) => {{
        let msg = $client.recv_msg().await.expect("Failed to recv");
        match msg {
            Message::Close(_) => (),
            m => panic!("Received unexpected message: {m:?}"),
        }
    }};
}

fn create_server(ctx: &Arc<Context>, opts: ServerOptions) -> Arc<Server> {
    do_create_server(ctx, opts).expect("Failed to create server")
}

fn new_channel(topic: &str, ctx: &Arc<Context>) -> Arc<RawChannel> {
    ChannelBuilder::new(topic)
        .message_encoding("message_encoding")
        .schema(Schema::new(
            "schema_name",
            "schema_encoding",
            b"schema_data",
        ))
        .metadata(maplit::btreemap! {"key".to_string() => "value".to_string()})
        .context(ctx)
        .build_raw()
        .expect("Failed to create channel")
}

#[traced_test]
#[tokio::test]
async fn test_client_connect() {
    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            session_id: Some("mock_sess_id".to_string()),
            name: Some("mock_server".to_string()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    let msg = expect_recv!(client, ServerMessage::ServerInfo);
    assert_eq!(
        msg,
        ServerInfo::new("mock_server")
            .with_metadata(maplit::hashmap! {"fg-library".into() => get_library_identifier()})
            .with_session_id("mock_sess_id")
    );

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
#[cfg(feature = "websocket-tls")]
async fn test_secure_client_connect() {
    let ctx = Context::new();
    let ca_params = CertificateParams::default();
    let ca_key = KeyPair::generate().expect("default keygen will succeed");
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .expect("failed to sign CA cert");
    let issuer = Issuer::new(ca_params, ca_key);

    let host = "127.0.0.1";
    let params = CertificateParams::new(vec![host.to_string()]).expect("SAN is valid");

    let key = KeyPair::generate().expect("default keygen will succeed");
    let cert = params
        .signed_by(&key, &issuer)
        .expect("failed to sign cert");

    let server = create_server(
        &ctx,
        ServerOptions {
            session_id: Some("tls_sess_id".to_string()),
            tls_identity: Some(TlsIdentity {
                cert: cert.pem().as_bytes().to_vec(),
                key: key.serialize_pem().as_bytes().to_vec(),
            }),
            ..Default::default()
        },
    );
    let addr = server.start(host, 0).await.expect("Failed to start server");

    let mut client = WebSocketClient::connect_secure(addr.to_string(), ca_cert)
        .await
        .expect("Failed to connect");

    let msg = expect_recv!(client, ServerMessage::ServerInfo);
    assert_eq!(msg.session_id, Some("tls_sess_id".to_string()));

    let _ = server.stop();
}

#[cfg(feature = "websocket-tls")]
#[traced_test]
#[tokio::test]
async fn test_invalid_tls_config() {
    let ctx = Context::new();
    let cert = rcgen::generate_simple_self_signed(vec![])
        .expect("default certgen will succeed")
        .cert;
    let key = KeyPair::generate().expect("default keygen will succeed");

    let result = do_create_server(
        &ctx,
        ServerOptions {
            name: Some("invalid_tls_server".to_string()),
            tls_identity: Some(TlsIdentity {
                cert: cert.pem().as_bytes().to_vec(),
                key: key.serialize_pem().as_bytes().to_vec(),
            }),
            ..Default::default()
        },
    );
    assert!(result.is_err());

    let error = result.err();
    assert!(matches!(&error, Some(FoxgloveError::ConfigurationError(_))));
    assert!(error.unwrap().to_string().contains("KeyMismatch"));
}

#[traced_test]
#[tokio::test]
async fn test_handshake_with_unknown_subprotocol_fails_on_client() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut request = format!("ws://{addr}/")
        .into_client_request()
        .expect("Failed to build request");

    request.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_static("unknown"),
    );

    let result = tokio_tungstenite::connect_async(request).await;
    assert!(result.is_err());
    assert_eq!(
        result.unwrap_err().to_string(),
        "HTTP error: 400 Bad Request"
    );
    assert!(logs_contain("Dropping client"));
}

#[traced_test]
#[tokio::test]
async fn test_handshake_with_no_subprotocol_fails_upgrade() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut request = format!("ws://{addr}/")
        .into_client_request()
        .expect("Failed to build request");

    request
        .headers_mut()
        .insert("some-other-header", HeaderValue::from_static("1"));

    let result = tokio_tungstenite::connect_async(request).await;
    assert!(result.is_err());
    assert_eq!(
        result.unwrap_err().to_string(),
        "HTTP error: 400 Bad Request"
    );
    assert!(logs_contain("Dropping client"));
}

#[traced_test]
#[tokio::test]
async fn test_handshake_with_multiple_subprotocols() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let request = format!("ws://{addr}/")
        .into_client_request()
        .expect("Failed to build request");

    // The server prefers foxglove.sdk.v1.1 regardless of the order in which the client lists
    // subprotocols.
    let mut req1 = request.clone();
    let header = format!("{SUBPROTOCOL_V1}, {SUBPROTOCOL_V1_1}");
    req1.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(&header).unwrap(),
    );

    let (_, response) = tokio_tungstenite::connect_async(req1)
        .await
        .expect("Failed to connect");

    assert_eq!(
        response.headers().get("sec-websocket-protocol"),
        Some(&HeaderValue::from_static(SUBPROTOCOL_V1_1))
    );

    // In req2, the client's preferred (initial) subprotocol is not valid
    let mut req2 = request.clone();
    let header = format!("unknown, {SUBPROTOCOL_V1}, another");
    req2.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_str(&header).unwrap(),
    );

    let (_, response) = tokio_tungstenite::connect_async(req2)
        .await
        .expect("Failed to connect");

    assert_eq!(
        response.headers().get("sec-websocket-protocol"),
        Some(&HeaderValue::from_static(SUBPROTOCOL_V1))
    );

    // A client that only offers foxglove.sdk.v1.1 is accepted as well.
    let mut req3 = request.clone();
    req3.headers_mut().insert(
        "sec-websocket-protocol",
        HeaderValue::from_static(SUBPROTOCOL_V1_1),
    );

    let (_, response) = tokio_tungstenite::connect_async(req3)
        .await
        .expect("Failed to connect");

    assert_eq!(
        response.headers().get("sec-websocket-protocol"),
        Some(&HeaderValue::from_static(SUBPROTOCOL_V1_1))
    );

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_advertise_schema_table_deduplicates_schemas() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let schema_a = Schema::new("A", "jsonschema", br#"{"type":"object"}"#);
    let schema_b = Schema::new("B", "protobuf", &[0xde, 0xad, 0xbe, 0xef]);
    let make_channel = |topic: &str, schema: Option<Schema>| {
        let mut builder = ChannelBuilder::new(topic)
            .message_encoding("json")
            .context(&ctx);
        if let Some(schema) = schema {
            builder = builder.schema(schema);
        }
        builder.build_raw().expect("Failed to create channel")
    };

    // Channels that exist before the client connects are advertised in one batch.
    let ch_a1 = make_channel("/a1", Some(schema_a.clone()));
    let ch_a2 = make_channel("/a2", Some(schema_a.clone()));
    let ch_none = make_channel("/none", None);

    let mut client = WebSocketClient::connect_v1_1(format!("{addr}"))
        .await
        .expect("Failed to connect");
    assert_eq!(client.subprotocol(), Subprotocol::V1_1);
    expect_recv!(client, ServerMessage::ServerInfo);

    let msg = expect_recv!(client, ServerMessage::AdvertiseWithSchemaTable);
    assert_eq!(msg.schemas.len(), 1);
    assert_eq!(msg.schemas[0].id, 1);
    assert_eq!(msg.schemas[0].name, "A");
    assert_eq!(msg.schemas[0].encoding, "jsonschema");
    assert_eq!(msg.schemas[0].data, r#"{"type":"object"}"#);
    let by_id: HashMap<u64, _> = msg.channels.iter().map(|c| (c.id, c)).collect();
    assert_eq!(by_id.len(), 3);
    assert_eq!(by_id[&ch_a1.id().into()].schema_id, Some(1));
    assert_eq!(by_id[&ch_a2.id().into()].schema_id, Some(1));
    assert_eq!(by_id[&ch_none.id().into()].schema_id, None);
    assert_eq!(by_id[&ch_none.id().into()].topic, "/none");

    // A later channel with an already-sent schema references it without resending it.
    let ch_a3 = make_channel("/a3", Some(schema_a.clone()));
    let msg = expect_recv!(client, ServerMessage::AdvertiseWithSchemaTable);
    assert!(msg.schemas.is_empty());
    assert_eq!(msg.channels.len(), 1);
    assert_eq!(msg.channels[0].id, u64::from(ch_a3.id()));
    assert_eq!(msg.channels[0].schema_id, Some(1));

    // A new schema gets the next connection-local ID, with binary data base64-encoded.
    let ch_b = make_channel("/b", Some(schema_b.clone()));
    let msg = expect_recv!(client, ServerMessage::AdvertiseWithSchemaTable);
    assert_eq!(msg.schemas.len(), 1);
    assert_eq!(msg.schemas[0].id, 2);
    assert_eq!(msg.schemas[0].name, "B");
    assert_eq!(msg.schemas[0].data, "3q2+7w==");
    assert_eq!(msg.channels[0].id, u64::from(ch_b.id()));
    assert_eq!(msg.channels[0].schema_id, Some(2));

    // Unadvertising every channel for a schema does not free its ID: the schema remains cached
    // for the connection, so re-adding a channel reuses the ID without resending the schema.
    ctx.remove_channel(ch_b.id());
    let msg = expect_recv!(client, ServerMessage::Unadvertise);
    assert_eq!(msg.channel_ids, vec![u64::from(ch_b.id())]);
    let ch_b2 = make_channel("/b2", Some(schema_b.clone()));
    let msg = expect_recv!(client, ServerMessage::AdvertiseWithSchemaTable);
    assert!(msg.schemas.is_empty());
    assert_eq!(msg.channels[0].id, u64::from(ch_b2.id()));
    assert_eq!(msg.channels[0].schema_id, Some(2));

    // Subscriptions and message data work the same as with v1.
    let subscribe_msg = Subscribe::new([Subscription::new(7, ch_a1.id().into())]);
    client.send(&subscribe_msg).await.expect("Failed to send");
    assert_eventually(|| ch_a1.num_sinks() == 1).await;
    ch_a1.log(b"{}");
    let msg = expect_recv!(client, ServerMessage::MessageData);
    assert_eq!(msg.subscription_id, 7);

    // Schema tables are per connection: a second foxglove.sdk.v1.1 client starts from ID 1 and
    // receives every schema, while a foxglove.sdk.v1 client still receives inline schemas.
    let mut client2 = WebSocketClient::connect_v1_1(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client2, ServerMessage::ServerInfo);
    let msg = expect_recv!(client2, ServerMessage::AdvertiseWithSchemaTable);
    let mut schema_ids: Vec<_> = msg.schemas.iter().map(|s| s.id).collect();
    schema_ids.sort_unstable();
    assert_eq!(schema_ids, [1, 2]);
    assert_eq!(msg.channels.len(), 5);

    let mut client_v1 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    assert_eq!(client_v1.subprotocol(), Subprotocol::V1);
    expect_recv!(client_v1, ServerMessage::ServerInfo);
    let msg = expect_recv!(client_v1, ServerMessage::Advertise);
    assert_eq!(msg.channels.len(), 5);
    let inline = msg
        .channels
        .iter()
        .find(|c| c.id == u64::from(ch_a1.id()))
        .expect("channel advertised");
    assert_eq!(inline.schema_name, "A");
    assert_eq!(inline.schema_encoding.as_deref(), Some("jsonschema"));
    assert_eq!(inline.schema, r#"{"type":"object"}"#);

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_clear_session_resends_schema_definition() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let schema = Schema::new("A", "jsonschema", br#"{"type":"object"}"#);
    let ch1 = ChannelBuilder::new("/first")
        .message_encoding("json")
        .schema(schema.clone())
        .context(&ctx)
        .build_raw()
        .expect("Failed to create channel");

    let mut client = WebSocketClient::connect_v1_1(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);
    let msg = expect_recv!(client, ServerMessage::AdvertiseWithSchemaTable);
    assert_eq!(msg.schemas.len(), 1);
    assert_eq!(msg.schemas[0].id, 1);
    assert_eq!(msg.schemas[0].name, "A");
    assert_eq!(msg.channels[0].id, u64::from(ch1.id()));
    assert_eq!(msg.channels[0].schema_id, Some(1));

    server.clear_session(Some("session-2".into()));
    let info = expect_recv!(client, ServerMessage::ServerInfo);
    assert_eq!(info.session_id.as_deref(), Some("session-2"));

    let ch2 = ChannelBuilder::new("/second")
        .message_encoding("json")
        .schema(schema)
        .context(&ctx)
        .build_raw()
        .expect("Failed to create channel");
    let msg = expect_recv!(client, ServerMessage::AdvertiseWithSchemaTable);
    assert_eq!(
        msg.schemas.len(),
        1,
        "the schema is defined again after serverInfo"
    );
    assert_eq!(msg.schemas[0].id, 1);
    assert_eq!(msg.schemas[0].name, "A");
    assert_eq!(msg.schemas[0].data, r#"{"type":"object"}"#);
    assert_eq!(msg.channels.len(), 1);
    assert_eq!(msg.channels[0].id, u64::from(ch2.id()));
    assert_eq!(msg.channels[0].schema_id, Some(1));

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_advertise_to_client() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let ch = new_channel("/foo", &ctx);

    // Create a channel that requires a schema, but doesn't have one. This won't be advertised.
    let ch2 = ChannelBuilder::new("/bar")
        .message_encoding("flatbuffer")
        .context(&ctx)
        .build_raw()
        .expect("Failed to create channel");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    let msg = expect_recv!(client, ServerMessage::Advertise);
    assert_eq!(msg.channels.len(), 1);
    let adv_ch = &msg.channels[0];
    assert_eq!(adv_ch.id, u64::from(ch.id()));
    assert_eq!(adv_ch.topic, ch.topic());

    ch.log(b"foo bar");
    ch2.log(b"{\"a\":1}");

    let subscription_id = 42;
    let subscribe_msg = Subscribe::new([Subscription::new(subscription_id, ch.id().into())]);
    client.send(&subscribe_msg).await.expect("Failed to send");

    // Allow the server to process the subscription
    assert_eventually(|| dbg!(ch.num_sinks()) == 1).await;

    ch.log(b"{\"a\":1}");

    let msg = expect_recv!(client, ServerMessage::MessageData);
    assert_eq!(msg.subscription_id, subscription_id);

    let subscriptions = recording_listener.take_subscribe();
    assert_eq!(subscriptions.len(), 1);
    assert_eq!(subscriptions[0].1.id, ch.id());
    assert_eq!(subscriptions[0].1.topic, ch.topic());

    // Send a duplicate subscribe message, get an error.
    client.send(&subscribe_msg).await.expect("Failed to send");
    let msg = expect_recv!(client, ServerMessage::Status);
    assert_eq!(
        msg,
        Status::warning(format!(
            "Client is already subscribed to channel: {}; ignoring subscription",
            ch.id(),
        ))
    );

    // Remove the channels
    ctx.remove_channel(ch.id());
    ctx.remove_channel(ch2.id());

    // Ensure we get an unadvertise message only for the first channel
    let msg = expect_recv!(client, ServerMessage::Unadvertise);
    assert_eq!(msg.channel_ids.len(), 1);
    assert_eq!(msg.channel_ids[0], u64::from(ch.id()));

    assert!(client.recv().now_or_never().is_none());

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_advertise_schemaless_channels() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    // Client receives the correct advertisement for schemaless JSON
    let json_chan = ChannelBuilder::new("/schemaless_json")
        .message_encoding("json")
        .context(&ctx)
        .build_raw()
        .expect("Failed to create channel");

    json_chan.log(b"{\"a\": 1}");

    let msg = expect_recv!(client, ServerMessage::Advertise);
    let adv_chan = msg.channels.first().expect("not empty");
    assert_eq!(adv_chan.id, u64::from(json_chan.id()));
    assert_eq!(adv_chan.topic, json_chan.topic());

    // Client receives no advertisements for other schemaless channels (not supported)
    let invalid_chan = ChannelBuilder::new("/schemaless_other")
        .message_encoding("protobuf")
        .context(&ctx)
        .build_raw()
        .expect("Failed to create channel");

    invalid_chan.log(b"1");

    assert!(client.recv().now_or_never().is_none());

    assert!(logs_contain(
        "Ignoring advertise channel for /schemaless_other because a schema is required"
    ));

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_log_only_to_subscribers() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );

    let ch1 = new_channel("/foo", &ctx);
    let ch2 = new_channel("/bar", &ctx);
    let ch3 = new_channel("/baz", &ctx);

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client1 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    let mut client2 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    let mut client3 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    // client1 subscribes to ch1; client2 subscribes to ch2; client3 unsubscribes from all
    // Read the server info message from each
    expect_recv!(client1, ServerMessage::ServerInfo);
    expect_recv!(client2, ServerMessage::ServerInfo);
    expect_recv!(client3, ServerMessage::ServerInfo);

    // Read the channel advertisement from each client for all 3 channels
    let expect_ch_ids: Vec<_> = [&ch1, &ch2, &ch3]
        .iter()
        .map(|c| u64::from(c.id()))
        .collect();
    for client in [&mut client1, &mut client2, &mut client3] {
        let msg = expect_recv!(client, ServerMessage::Advertise);
        let mut ch_ids: Vec<_> = msg.channels.iter().map(|c| c.id).collect();
        ch_ids.sort_unstable();
        assert_eq!(&ch_ids, &expect_ch_ids);
    }

    client1
        .send(&Subscribe::new([Subscription::new(1, ch1.id().into())]))
        .await
        .expect("Failed to send");

    client2
        .send(&Subscribe::new([Subscription::new(2, ch2.id().into())]))
        .await
        .expect("Failed to send");

    // Allow the server to process the subscriptions
    assert_eventually(|| dbg!(ch1.num_sinks()) == 1 && dbg!(ch2.num_sinks()) == 1).await;

    client3
        .send(&Subscribe::new([
            Subscription::new(111, ch1.id().into()),
            Subscription::new(222, ch2.id().into()),
        ]))
        .await
        .expect("Failed to send");

    // Allow the server to process the subscriptions
    assert_eventually(|| dbg!(ch1.num_sinks()) == 2 && dbg!(ch2.num_sinks()) == 2).await;

    client3
        .send(&Unsubscribe::new([111, 222]))
        .await
        .expect("Failed to send");

    // Allow the server to process the unsubscriptions
    assert_eventually(|| dbg!(ch1.num_sinks()) == 1 && dbg!(ch2.num_sinks()) == 1).await;

    let subscriptions = recording_listener.take_subscribe();
    assert_eq!(subscriptions.len(), 4);
    assert_eq!(subscriptions[0].1.id, ch1.id());
    assert_eq!(subscriptions[1].1.id, ch2.id());
    assert_eq!(subscriptions[2].1.id, ch1.id());
    assert_eq!(subscriptions[3].1.id, ch2.id());
    assert_eq!(subscriptions[0].1.topic, ch1.topic());
    assert_eq!(subscriptions[1].1.topic, ch2.topic());
    assert_eq!(subscriptions[2].1.topic, ch1.topic());
    assert_eq!(subscriptions[3].1.topic, ch2.topic());

    let unsubscriptions = recording_listener.take_unsubscribe();
    assert_eq!(unsubscriptions.len(), 2);
    assert_eq!(unsubscriptions[0].1.id, ch1.id());
    assert_eq!(unsubscriptions[1].1.id, ch2.id());
    assert_eq!(unsubscriptions[0].1.topic, ch1.topic());
    assert_eq!(unsubscriptions[1].1.topic, ch2.topic());

    let metadata = PartialMetadata {
        log_time: Some(123456),
    };
    ch3.log_with_meta(b"channel3", metadata);
    ch2.log_with_meta(b"channel2", metadata);
    ch1.log_with_meta(b"channel1", metadata);

    // Receive the message for client1 and client2
    let msg = expect_recv!(client1, ServerMessage::MessageData);
    assert_eq!(msg.subscription_id, 1);
    assert_eq!(msg.log_time, 123456);
    assert_eq!(msg.data, Cow::Borrowed(b"channel1"));

    let msg = expect_recv!(client2, ServerMessage::MessageData);
    assert_eq!(msg.subscription_id, 2);
    assert_eq!(msg.log_time, 123456);
    assert_eq!(msg.data, Cow::Borrowed(b"channel2"));

    // Client 3 should not receive any messages since it unsubscribed from all channels
    assert!(client3.recv().now_or_never().is_none());

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_server_transmits_empty_message() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let ch = new_channel("/empty", &ctx);

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);
    expect_recv!(client, ServerMessage::Advertise);

    let subscription_id = 7;
    client
        .send(&Subscribe::new([Subscription::new(
            subscription_id,
            ch.id().into(),
        )]))
        .await
        .expect("Failed to subscribe");

    assert_eventually(|| ch.num_sinks() == 1).await;

    let metadata = PartialMetadata {
        log_time: Some(987654),
    };
    ch.log_with_meta(b"", metadata);

    let msg = expect_recv!(client, ServerMessage::MessageData);
    assert_eq!(msg.subscription_id, subscription_id);
    assert_eq!(msg.log_time, 987654);
    assert!(msg.data.is_empty(), "expected empty MessageData payload");

    let _ = server.stop();
}

#[tokio::test]
async fn test_on_unsubscribe_called_after_disconnect() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );

    let chan = new_channel("/foo", &ctx);
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);
    expect_recv!(client, ServerMessage::Advertise);

    client
        .send(&Subscribe::new([Subscription::new(1, chan.id().into())]))
        .await
        .expect("Failed to send");

    // Allow the server to process the subscriptions
    assert_eventually(|| dbg!(chan.num_sinks()) == 1).await;

    let subscriptions = recording_listener.take_subscribe();
    assert_eq!(subscriptions.len(), 1);

    let unsubscriptions = recording_listener.take_unsubscribe();
    assert_eq!(unsubscriptions.len(), 0);

    // Disconnect the client without unsubscribing explicitly
    client.close().await.expect("Failed to close");

    // Allow the server to process the disconnection
    assert_eventually(|| dbg!(chan.num_sinks()) == 0).await;

    let unsubscriptions = recording_listener.take_unsubscribe();
    assert_eq!(unsubscriptions.len(), 1);

    let _ = server.stop();
}

#[tokio::test]
async fn test_on_client_unadvertise_called_after_disconnect() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::ClientPublish])),
            supported_encodings: Some(IndexSet::from(["json".to_string()])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    let advertise =
        client::Advertise::new([client::advertise::Channel::builder(1, "/test", "json")
            .build()
            .unwrap()]);
    client.send(&advertise).await.expect("Failed to send");

    // Allow the server to process the advertisement
    assert_eventually(|| recording_listener.client_advertise_len() == 1).await;
    assert_eq!(recording_listener.client_unadvertise_len(), 0);

    // Disconnect the client without unadvertising explicitly
    client.close().await.expect("Failed to close");

    // The unadvertisement is replayed to the listener on disconnect
    assert_eventually(|| recording_listener.client_unadvertise_len() == 1).await;
    let unadvertises = recording_listener.take_client_unadvertise();
    assert_eq!(unadvertises.len(), 1);
    assert_eq!(unadvertises[0].1.topic, "/test");

    let _ = server.stop();
}

#[tokio::test]
async fn test_on_unsubscribe_called_after_channel_removal() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );

    let chan = new_channel("/foo", &ctx);
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);
    expect_recv!(client, ServerMessage::Advertise);

    client
        .send(&Subscribe::new([Subscription::new(1, chan.id().into())]))
        .await
        .expect("Failed to send");

    // Allow the server to process the subscription
    assert_eventually(|| dbg!(chan.num_sinks()) == 1).await;

    let subscriptions = recording_listener.take_subscribe();
    assert_eq!(subscriptions.len(), 1);

    let unsubscriptions = recording_listener.take_unsubscribe();
    assert_eq!(unsubscriptions.len(), 0);

    // Remove the channel from the context while a subscription is active
    ctx.remove_channel(chan.id());

    // Expect an Unadvertise message
    let msg = expect_recv!(client, ServerMessage::Unadvertise);
    assert_eq!(msg.channel_ids.len(), 1);
    assert_eq!(msg.channel_ids[0], u64::from(chan.id()));

    // on_unsubscribe should have been called for the active subscription
    let unsubscriptions = recording_listener.take_unsubscribe();
    assert_eq!(unsubscriptions.len(), 1);
    assert_eq!(unsubscriptions[0].1.id, chan.id());
    assert_eq!(unsubscriptions[0].1.topic, chan.topic());

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_error_when_client_publish_unsupported() {
    // Server does not support clientPublish capability by default
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    let advertise = Advertise::new([client::advertise::Channel::builder(1, "/test", "json")
        .build()
        .unwrap()]);
    client
        .send(&advertise)
        .await
        .expect("Failed to send advertisement");

    // Server should respond with an error status
    let msg = expect_recv!(client, ServerMessage::Status);
    assert_eq!(
        msg,
        Status::error("Server does not support clientPublish capability")
    );

    client.close().await.expect("Failed to close");
    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_error_status_message() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    {
        client
            .send(Message::text("nonsense".to_string()))
            .await
            .expect("Failed to send message");

        assert_eq!(
            expect_recv!(client, ServerMessage::Status),
            Status::error("Invalid message: expected ident at line 1 column 2")
        );
    }

    {
        client
            .send(&Subscribe::new([Subscription::new(1, 555)]))
            .await
            .expect("Failed to send message");

        assert_eq!(
            expect_recv!(client, ServerMessage::Status),
            Status::error("Unknown channel ID: 555")
        );
    }

    {
        client
            .send(Message::binary(vec![0xff]))
            .await
            .expect("Failed to send message");

        assert_eq!(
            expect_recv!(client, ServerMessage::Status),
            Status::error("Invalid message: Unknown binary opcode 255")
        );
    }

    let _ = server.stop();
}

fn svc_unreachable(_: super::service::Request) -> Result<Bytes, String> {
    unreachable!("this service handler is never invoked")
}

#[tokio::test]
async fn test_service_registration_not_supported() {
    // Can't register services if we don't declare support.
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let svc = Service::builder("/s", ServiceSchema::new("")).handler_fn(svc_unreachable);
    assert_matches!(
        server.add_services(vec![svc]),
        Err(FoxgloveError::ServicesNotSupported)
    );
}

#[tokio::test]
async fn test_service_registration_missing_request_encoding() {
    // Can't register a service with no encoding unless we declare global encodings.
    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Services])),
            ..Default::default()
        },
    );
    let svc = Service::builder("/s", ServiceSchema::new("")).handler_fn(svc_unreachable);
    assert_matches!(
        server.add_services(vec![svc]),
        Err(FoxgloveError::MissingRequestEncoding(_))
    );
}

#[tokio::test]
async fn test_initial_service_missing_request_encoding() {
    // Services configured at creation time are also validated for request encodings.
    let ctx = Context::new();
    let svc = Service::builder("/s", ServiceSchema::new("")).handler_fn(svc_unreachable);
    let result = do_create_server(
        &ctx,
        ServerOptions {
            services: HashMap::from([(svc.name().to_string(), svc)]),
            ..Default::default()
        },
    );
    assert!(matches!(
        result,
        Err(FoxgloveError::MissingRequestEncoding(_))
    ));
}

#[tokio::test]
async fn test_service_registration_duplicate_name() {
    // Can't register a service with no encoding unless we declare global encodings.
    let ctx = Context::new();
    let sa1 = Service::builder("/a", ServiceSchema::new("")).handler_fn(svc_unreachable);
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Services])),
            services: HashMap::from([(sa1.name().to_string(), sa1)]),
            supported_encodings: Some(IndexSet::from(["ros1msg".into()])),
            ..Default::default()
        },
    );

    let sa2 = Service::builder("/a", ServiceSchema::new("")).handler_fn(svc_unreachable);
    assert_matches!(
        server.add_services(vec![sa2]),
        Err(FoxgloveError::DuplicateService(_))
    );

    let sb1 = Service::builder("/b", ServiceSchema::new("")).handler_fn(svc_unreachable);
    let sb2 = Service::builder("/b", ServiceSchema::new("")).handler_fn(svc_unreachable);
    assert_matches!(
        server.add_services(vec![sb1, sb2]),
        Err(FoxgloveError::DuplicateService(_))
    );
}

#[traced_test]
#[tokio::test]
async fn test_publish_status_message() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    let statuses = [
        Status::info("Hello, world!").with_id("123"),
        Status::warning("Situation unusual"),
        Status::error("Reactor core overload!").with_id("abc"),
    ];
    for status in statuses {
        server.publish_status(status.clone());
        let msg = expect_recv!(client, ServerMessage::Status);
        assert_eq!(msg, status);
    }
}

#[traced_test]
#[tokio::test]
async fn test_remove_status() {
    let ctx = Context::new();
    let server = create_server(&ctx, ServerOptions::default());
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client1 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    let mut client2 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client1, ServerMessage::ServerInfo);
    expect_recv!(client2, ServerMessage::ServerInfo);

    // These don't have to exist, and aren't checked
    let ids = vec!["123".to_string(), "abc".to_string()];
    server.remove_status(ids.clone());
    for mut client in [client1, client2] {
        let msg = expect_recv!(client, ServerMessage::RemoveStatus);
        assert_eq!(msg.status_ids, ids);
    }
}

#[traced_test]
#[tokio::test]
async fn test_send_status_to_single_client() {
    let recording_listener = Arc::new(RecordingServerListener::new());
    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::ClientPublish])),
            supported_encodings: Some(IndexSet::from(["json".to_string()])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client1 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    let mut client2 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client1, ServerMessage::ServerInfo);
    expect_recv!(client2, ServerMessage::ServerInfo);

    // Advertise a channel from client1 to learn its client ID.
    let advertise =
        client::Advertise::new([client::advertise::Channel::builder(1, "/test", "json")
            .build()
            .unwrap()]);
    client1
        .send(&advertise)
        .await
        .expect("Failed to send advertisement");
    assert_eventually(|| recording_listener.client_advertise_len() == 1).await;
    let client1_id = recording_listener.take_client_advertise()[0].0;

    let status = Status::warning("Only for client 1").with_id("c1");
    server.send_status(client1_id, status.clone());
    let msg = expect_recv!(client1, ServerMessage::Status);
    assert_eq!(msg, status);

    // client2 didn't receive the status, so the next broadcast is the first status it sees.
    let fence = Status::error("fence 1");
    server.publish_status(fence.clone());
    let msg = expect_recv!(client2, ServerMessage::Status);
    assert_eq!(msg, fence);
    let msg = expect_recv!(client1, ServerMessage::Status);
    assert_eq!(msg, fence);

    // Disconnected and unknown clients are ignored.
    client1.close().await.expect("Failed to close");
    assert_eventually(|| server.client_count() == 1).await;
    server.send_status(client1_id, Status::error("client 1 is gone"));
    server.send_status(ClientId::from(u32::MAX), Status::error("nobody"));
    let fence = Status::error("fence 2");
    server.publish_status(fence.clone());
    let msg = expect_recv!(client2, ServerMessage::Status);
    assert_eq!(msg, fence);

    let _ = server.stop();
}

/// Replies to each client advertisement with an error status sent only to the advertising client.
#[derive(Default)]
struct StatusOnAdvertiseListener {
    server: OnceLock<Weak<Server>>,
}

impl ServerListener for StatusOnAdvertiseListener {
    fn on_client_advertise(&self, client: Client, channel: &ClientChannel) {
        let server = self
            .server
            .get()
            .and_then(Weak::upgrade)
            .expect("server should be alive");
        server.send_status(
            client.id(),
            Status::error(format!("Advertisement of {} rejected", channel.topic)),
        );
    }
}

#[traced_test]
#[tokio::test]
async fn test_send_status_from_client_advertise_callback() {
    let listener = Arc::new(StatusOnAdvertiseListener::default());
    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::ClientPublish])),
            supported_encodings: Some(IndexSet::from(["json".to_string()])),
            listener: Some(listener.clone()),
            ..Default::default()
        },
    );
    listener
        .server
        .set(Arc::downgrade(&server))
        .expect("server should only be set once");
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client1 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    let mut client2 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client1, ServerMessage::ServerInfo);
    expect_recv!(client2, ServerMessage::ServerInfo);

    let advertise =
        client::Advertise::new([client::advertise::Channel::builder(1, "/test", "json")
            .build()
            .unwrap()]);
    client1
        .send(&advertise)
        .await
        .expect("Failed to send advertisement");
    let msg = expect_recv!(client1, ServerMessage::Status);
    assert_eq!(msg, Status::error("Advertisement of /test rejected"));

    // client2 didn't receive the status, so the next broadcast is the first status it sees.
    let fence = Status::error("fence");
    server.publish_status(fence.clone());
    let msg = expect_recv!(client2, ServerMessage::Status);
    assert_eq!(msg, fence);

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_client_advertising() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::ClientPublish])),
            supported_encodings: Some(IndexSet::from(["json".to_string()])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    let channel_id = 1;
    let data = b"{\"a\":1}";
    let msg_data = client::MessageData::new(channel_id, data);

    // Send before advertising: message is dropped
    client
        .send(&msg_data)
        .await
        .expect("Failed to send binary message");

    // No message sent to listener
    assert!(recording_listener.take_message_data().is_empty());

    let advertise =
        client::Advertise::new([
            client::advertise::Channel::builder(channel_id, "/test", "json")
                .build()
                .unwrap(),
        ]);
    client
        .send(&advertise)
        .await
        .expect("Failed to send advertisement");

    // Send duplicate advertisement: no effect
    client
        .send(&advertise)
        .await
        .expect("Failed to send advertisement");

    // Send message after advertising
    client
        .send(&msg_data)
        .await
        .expect("Failed to send binary message");

    // Send a zero-length message payload on the same channel.
    client
        .send(&client::MessageData::new(channel_id, &[][..]))
        .await
        .expect("Failed to send empty MessageData");

    // Does not error on a binary message with no opcode
    client
        .send(Message::binary(vec![]))
        .await
        .expect("Failed to send empty binary message");

    let unadvertise = client::Unadvertise::new([channel_id]);
    client
        .send(&unadvertise)
        .await
        .expect("Failed to send unadvertise");

    // Should be ignored
    client
        .send(&unadvertise)
        .await
        .expect("Failed to send unadvertise");

    assert_eventually(|| {
        dbg!(recording_listener.message_data_len()) == 2
            && dbg!(recording_listener.client_advertise_len()) == 1
            && dbg!(recording_listener.client_unadvertise_len()) == 1
    })
    .await;

    // Server should have received both messages (in order): the non-empty payload first,
    // then the zero-length payload.
    let received = recording_listener.take_message_data();
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].channel.id, ClientChannelId::new(1));
    assert_eq!(received[0].data, data);
    assert_eq!(received[1].channel.id, ClientChannelId::new(1));
    assert!(
        received[1].data.is_empty(),
        "expected zero-length client MessageData",
    );

    // Server should have ignored the duplicate advertisement
    let advertisements = recording_listener.take_client_advertise();
    assert_eq!(advertisements.len(), 1);
    assert_eq!(advertisements[0].1.id, ClientChannelId::new(channel_id));

    // Server should have received one unadvertise (and ignored the duplicate)
    let unadvertises = recording_listener.take_client_unadvertise();
    assert_eq!(unadvertises.len(), 1);
    assert_eq!(unadvertises[0].1.id, ClientChannelId::new(channel_id));

    client.close().await.expect("Failed to close");
    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_parameter_values_with_empty_values() {
    let ctx = Context::new();
    // NOTE: It's rare that a parameter will be manually initialized with an empty value like this. Per the
    // spec, a non-valued parameter should be treated as if it were unset.
    //
    // This also comes up in practice because ROS will return a rclcpp::Parameter with the requested name and an empty value
    // if a deleted parameter value is requested, or if a parameter is requested that has never been set.
    //
    // In this case, we don't want the server to send the parameter to the client and have it show up in the UI.
    let parameters = vec![Parameter::empty("some-nonexistent-value")];

    let listener = Arc::new(RecordingServerListener::new());
    listener.set_parameters_get_result(parameters);

    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            listener: Some(listener.clone()),
            ..Default::default()
        },
    );

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    client
        .send(&GetParameters::new(["some-nonexistent-value"]))
        .await
        .expect("Failed to request parameters");

    let msg = expect_recv!(client, ServerMessage::ParameterValues);

    // Expect the message to be an empty list
    assert_eq!(msg, ParameterValues::new([]));

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_parameter_values() {
    let ctx = Context::new();
    let recording_listener = Arc::new(RecordingServerListener::new());
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    // Send the Subscribe Parameter Update message for "some-float-value"
    // Otherwise we won't get the update after we publish it.
    client
        .send(&SubscribeParameterUpdates::new(["some-float-value"]))
        .await
        .expect("Failed to send subscribe parameter updates");

    expect_recv!(client, ServerMessage::ServerInfo);

    assert_eventually(|| dbg!(recording_listener.parameters_subscribe_len()) == 1).await;

    let parameter = Parameter::float64("some-float-value", 1.23);
    server.publish_parameter_values(vec![parameter.clone()]);

    let msg = expect_recv!(client, ServerMessage::ParameterValues);
    assert_eq!(msg, ParameterValues::new([parameter]));

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_parameter_unsubscribe_no_updates() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    // Send the Subscribe Parameter Update message for "some-float-value"
    client
        .send(&SubscribeParameterUpdates::new(["some-float-value"]))
        .await
        .expect("Failed to send subscribe parameter updates");

    // Send the Unsubscribe Parameter Update message for "some-float-value"
    client
        .send(&UnsubscribeParameterUpdates::new([
            "some-float-value",
            "baz",
        ]))
        .await
        .expect("Failed to send unsubscribe parameter updates");

    expect_recv!(client, ServerMessage::ServerInfo);

    assert_eventually(|| {
        dbg!(recording_listener.parameters_subscribe_len()) == 1
            && dbg!(recording_listener.parameters_unsubscribe_len()) == 1
    })
    .await;

    let parameter_names = recording_listener
        .take_parameters_subscribe()
        .pop()
        .unwrap();
    assert_eq!(parameter_names, vec!["some-float-value"]);

    let parameter_names = recording_listener
        .take_parameters_unsubscribe()
        .pop()
        .unwrap();
    assert_eq!(parameter_names, vec!["some-float-value"]);

    let parameter = Parameter::float64("some-float-value", 1.23);
    server.publish_parameter_values(vec![parameter]);

    // Sleep for a little while to give the server time to flush its queues, to ensure that it
    // doesn't send a parameter message to an unsubscribed client.
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    server.stop().unwrap().wait().await;

    // No parameter message was sent with the updated param before the Close message
    expect_recv_close!(client);
}

#[traced_test]
#[tokio::test]
async fn test_set_parameters() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    // Subscribe to "foo" and "bar"
    client
        .send(&SubscribeParameterUpdates::new(["foo", "bar"]))
        .await
        .expect("Failed to send subscribe parameter updates");

    assert_eventually(|| dbg!(recording_listener.parameters_subscribe_len()) == 1).await;

    let parameters = vec![
        Parameter::float64("foo", 1.0),
        Parameter::string("bar", "hello"),
        Parameter::bool("baz", true),
    ];
    client
        .send(&SetParameters::new(parameters.clone()).with_id("123"))
        .await
        .expect("Failed to send set parameters");

    expect_recv!(client, ServerMessage::ServerInfo);

    // setParameters returns the result of on_set_parameters, which for recording listener, just returns them back
    let msg = expect_recv!(client, ServerMessage::ParameterValues);
    assert_eq!(msg, ParameterValues::new(parameters.clone()).with_id("123"));

    // it will also publish the updated parameters returned from on_set_parameters
    // which will send just the parameters we're subscribed to.
    let msg = expect_recv!(client, ServerMessage::ParameterValues);
    assert_eq!(msg, ParameterValues::new(parameters[..2].to_vec()));

    let set_parameters = recording_listener.take_parameters_set().pop().unwrap();
    assert_eq!(set_parameters.request_id, Some("123".to_string()));
    assert_eq!(set_parameters.parameters, parameters);

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_get_parameters() {
    let parameters = vec![Parameter::float64("foo", 1.0)];
    let recording_listener = Arc::new(RecordingServerListener::new());
    recording_listener.set_parameters_get_result(parameters.clone());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    client
        .send(&GetParameters::new(["foo", "bar", "baz"]).with_id("123"))
        .await
        .expect("Failed to send get parameters");

    expect_recv!(client, ServerMessage::ServerInfo);
    let msg = expect_recv!(client, ServerMessage::ParameterValues);
    assert_eq!(msg.id, Some("123".into()));
    assert_eq!(msg.parameters, parameters);

    let get_parameters = recording_listener.take_parameters_get().pop().unwrap();
    assert_eq!(get_parameters.param_names, vec!["foo", "bar", "baz"]);
    assert_eq!(get_parameters.request_id, Some("123".to_string()));

    let _ = server.stop();
}

#[tokio::test]
async fn test_services() {
    let ok_svc = Service::builder("/ok", ServiceSchema::new("plain")).handler_fn(
        |req| -> Result<Bytes, String> {
            assert_eq!(req.service_name(), "/ok");
            assert_eq!(req.call_id(), CallId::new(99));
            let payload = req.into_payload();
            let mut response = BytesMut::with_capacity(payload.len());
            response.put(payload);
            response.reverse();
            Ok(response.freeze())
        },
    );
    let ok_svc_id = u32::from(ok_svc.id());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            services: [ok_svc]
                .into_iter()
                .map(|s| (s.name().to_string(), s))
                .collect(),
            supported_encodings: Some(IndexSet::from(["raw".to_string()])),
            ..Default::default()
        },
    );

    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client1 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client1, ServerMessage::ServerInfo);
    let msg = expect_recv!(client1, ServerMessage::AdvertiseServices);
    assert_eq!(
        msg.services,
        vec![advertise_services::Service::new(ok_svc_id, "/ok", "plain")]
    );

    // Send a request.
    let ok_req = ServiceCallRequest {
        service_id: ok_svc_id,
        call_id: 99,
        encoding: "raw".into(),
        payload: b"payload".into(),
    };
    client1.send(&ok_req).await.expect("Failed to send");

    // Validate the response.
    let msg = expect_recv!(client1, ServerMessage::ServiceCallResponse);
    assert_eq!(
        msg,
        ServiceCallResponse {
            service_id: ok_svc_id,
            call_id: 99,
            encoding: "raw".into(),
            payload: b"daolyap".into(),
        }
    );

    // Register a new service.
    let err_svc = Service::builder("/err", ServiceSchema::new("plain"))
        .handler_fn(|_| Err::<&[u8], _>("oh noes"));
    let err_svc_id = u32::from(err_svc.id());
    server
        .add_services(vec![err_svc])
        .expect("Failed to add service");

    let msg = expect_recv!(client1, ServerMessage::AdvertiseServices);
    assert_eq!(
        msg.services,
        vec![advertise_services::Service::new(
            err_svc_id, "/err", "plain"
        )]
    );

    // Send a request to the error service.
    client1
        .send(&ServiceCallRequest {
            service_id: err_svc_id,
            call_id: 11,
            encoding: "raw".into(),
            payload: b"payload".into(),
        })
        .await
        .expect("Failed to send");

    // Validate the error response.
    let msg = expect_recv!(client1, ServerMessage::ServiceCallFailure);
    assert_eq!(
        msg,
        ServiceCallFailure {
            service_id: err_svc_id,
            call_id: 11,
            message: "oh noes".into(),
        }
    );

    // New client sees both services immediately.
    let mut client2 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("failed to connect");
    expect_recv!(client2, ServerMessage::ServerInfo);
    let msg = expect_recv!(client2, ServerMessage::AdvertiseServices);
    assert_eq!(msg.services.len(), 2);
    drop(client2);

    // Unregister services.
    server.remove_services(["/ok"]);
    let msg = expect_recv!(client1, ServerMessage::UnadvertiseServices);
    assert_eq!(msg.service_ids, vec![ok_svc_id]);

    // Try to call the now-unregistered service.
    client1.send(&ok_req).await.expect("Failed to send");

    // Validate the error response.
    let msg = expect_recv!(client1, ServerMessage::ServiceCallFailure);
    assert_eq!(
        msg,
        ServiceCallFailure {
            service_id: ok_svc_id,
            call_id: 99,
            message: "Unknown service".into(),
        }
    );

    // Add a service that always panics.
    let panic_svc = Service::builder("/panic", ServiceSchema::new("raw"))
        .blocking_handler_fn(|_| -> Result<Bytes, String> { panic!("oh noes") });
    let panic_svc_id = u32::from(panic_svc.id());
    server
        .add_services(vec![panic_svc])
        .expect("Failed to add service");

    expect_recv!(client1, ServerMessage::AdvertiseServices);

    // Send a request to the panic service.
    client1
        .send(&ServiceCallRequest {
            service_id: panic_svc_id,
            call_id: 22,
            encoding: "raw".into(),
            payload: b"payload".into(),
        })
        .await
        .expect("Failed to send");

    // Validate the error response.
    let msg = expect_recv!(client1, ServerMessage::ServiceCallFailure);
    assert_eq!(
        msg,
        ServiceCallFailure {
            service_id: panic_svc_id,
            call_id: 22,
            message: "Internal server error: service failed to send a response".into(),
        }
    );
}

#[tokio::test]
async fn test_fetch_asset() {
    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Assets])),
            fetch_asset_handler: Some(Arc::new(BlockingAssetHandlerFn(Arc::new(
                |_client, uri: String| {
                    if uri.ends_with("error") {
                        Err("test error")
                    } else if uri.ends_with("panic") {
                        panic!("oh no")
                    } else {
                        Ok(b"test data")
                    }
                },
            )))),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    #[derive(Debug)]
    struct Case<'a> {
        uri: &'a str,
        expect: Result<&'a [u8], &'a str>,
    }
    impl<'a> Case<'a> {
        fn new(uri: &'a str, expect: Result<&'a [u8], &'a str>) -> Self {
            Self { uri, expect }
        }
    }
    let cases = [
        Case::new("https://example.com/asset.png", Ok(b"test data")),
        Case::new(
            "https://example.com/panic",
            Err("Internal server error: asset handler failed to send a response"),
        ),
        Case::new("https://example.com/error", Err("test error")),
    ];
    for (request_id, case) in cases.iter().enumerate() {
        dbg!(case);
        let request_id = request_id as u32;
        client
            .send(&FetchAsset::new(request_id, case.uri))
            .await
            .unwrap();

        let msg = expect_recv!(client, ServerMessage::FetchAssetResponse);
        match case.expect {
            Ok(data) => assert_eq!(msg, FetchAssetResponse::asset_data(request_id, data)),
            Err(err) => assert_eq!(msg, FetchAssetResponse::error_message(request_id, err)),
        }
    }
}

#[traced_test]
#[tokio::test]
async fn test_update_connection_graph() {
    let recording_listener = Arc::new(RecordingServerListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::ConnectionGraph])),
            listener: Some(recording_listener.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut initial_graph = ConnectionGraph::new();
    initial_graph.set_published_topic("topic1", ["publisher1".to_string()]);
    initial_graph.set_subscribed_topic("topic1", ["subscriber1".to_string()]);
    initial_graph.set_advertised_service("service1", ["provider1".to_string()]);
    server
        .replace_connection_graph(initial_graph)
        .expect("failed to update connection graph");

    assert_eq!(recording_listener.take_connection_graph_subscribe(), 0);
    assert_eq!(recording_listener.take_connection_graph_unsubscribe(), 0);

    // Connect a client and subscribe to graph updates.
    let mut c1 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("failed to connect");
    c1.send(&SubscribeConnectionGraph {}).await.unwrap();

    // There should be a server listener callback, since this is the first subscriber.
    assert_eventually(|| dbg!(recording_listener.take_connection_graph_subscribe() == 1)).await;

    // First client gets the complete initial state upon subscribing.
    expect_recv!(c1, ServerMessage::ServerInfo);
    let msg = expect_recv!(c1, ServerMessage::ConnectionGraphUpdate);
    assert_eq!(
        msg,
        ConnectionGraphUpdate {
            published_topics: vec![PublishedTopic::new("topic1", ["publisher1"]),],
            subscribed_topics: vec![SubscribedTopic::new("topic1", ["subscriber1"]),],
            advertised_services: vec![AdvertisedService::new("service1", ["provider1"]),],
            removed_topics: vec![],
            removed_services: vec![],
        }
    );

    // Connect a second client and subscribe to graph updates.
    let mut c2 = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("failed to connect");
    c2.send(&SubscribeConnectionGraph {}).await.unwrap();

    // Second client also gets the complete initial state.
    expect_recv!(c2, ServerMessage::ServerInfo);
    let msg = expect_recv!(c2, ServerMessage::ConnectionGraphUpdate);
    assert_eq!(
        msg,
        ConnectionGraphUpdate {
            published_topics: vec![PublishedTopic::new("topic1", ["publisher1"]),],
            subscribed_topics: vec![SubscribedTopic::new("topic1", ["subscriber1"]),],
            advertised_services: vec![AdvertisedService::new("service1", ["provider1"]),],
            removed_topics: vec![],
            removed_services: vec![],
        }
    );

    // There was no listener callback for subscribe, because c1 is already an active subscriber.
    assert_eq!(recording_listener.take_connection_graph_subscribe(), 0);

    // Close the client. No unsubscribe callback because c1 is still subscribed. Since the server
    // processes the client disconnect asynchronously, just sleep a little while.
    c2.close().await.expect("Failed to close");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(recording_listener.take_connection_graph_unsubscribe(), 0);

    let mut graph = ConnectionGraph::new();
    // Update publisher for topic1
    graph.set_published_topic("topic1", ["publisher2".to_string()]);
    // Add topic2, remove topic1
    graph.set_subscribed_topic("topic2", ["subscriber2".to_string()]);
    // Delete service1
    server
        .replace_connection_graph(graph)
        .expect("failed to update connection graph");

    let msg = expect_recv!(c1, ServerMessage::ConnectionGraphUpdate);
    assert_eq!(
        msg,
        ConnectionGraphUpdate {
            published_topics: vec![PublishedTopic::new("topic1", ["publisher2"]),],
            subscribed_topics: vec![SubscribedTopic::new("topic2", ["subscriber2"]),],
            advertised_services: vec![],
            removed_topics: vec![],
            removed_services: vec!["service1".to_string()],
        }
    );

    // Last client unsubscribes, expect a listener callback for that.
    assert_eq!(recording_listener.take_connection_graph_unsubscribe(), 0);
    c1.send(&UnsubscribeConnectionGraph {}).await.unwrap();
    assert_eventually(|| dbg!(recording_listener.take_connection_graph_unsubscribe() == 1)).await;

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_slow_client() {
    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            message_backlog_size: Some(1),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("failed to connect");

    // Publish more status messages than the client can handle
    for i in 0..50 {
        let status = Status::error(format!("msg{i}"));
        server.publish_status(status);
    }

    expect_recv!(client, ServerMessage::ServerInfo);

    for _ in 0..51 {
        // Client should have been disconnected
        let msg = expect_recv!(client, ServerMessage::Status);
        if msg.message.starts_with("msg") {
            continue;
        }
        assert_eq!(
            msg.message,
            "Disconnected because the message backlog on the server is full. The backlog size is configurable in the server setup."
        );
        break;
    }

    // Close message should be received
    expect_recv_close!(client);
    let _ = server.stop();
}

#[tokio::test]
async fn test_broadcast_time() {
    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Time])),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    server.broadcast_time(42);
    let msg = expect_recv!(client, ServerMessage::Time);
    assert_eq!(msg.timestamp, 42);
}

struct RecordingPlaybackControlListener {
    playback_request: Mutex<Option<PlaybackControlRequest>>,
}

impl RecordingPlaybackControlListener {
    fn new() -> Self {
        Self {
            playback_request: Mutex::new(None),
        }
    }

    fn get_request(&self) -> Option<PlaybackControlRequest> {
        if let Ok(request) = self.playback_request.lock() {
            request.clone()
        } else {
            None
        }
    }

    fn set_request(&self, updated: PlaybackControlRequest) {
        if let Ok(mut request) = self.playback_request.lock() {
            *request = Some(updated);
        }
    }
}

impl RecordingPlaybackControlListener {
    fn handle_request(&self, request: &PlaybackControlRequest) -> PlaybackState {
        let status = match request.playback_command {
            PlaybackCommand::Play => PlaybackStatus::Playing,
            PlaybackCommand::Pause => PlaybackStatus::Paused,
        };

        PlaybackState {
            status,
            current_time: request.seek_time.unwrap_or(0),
            playback_speed: request.playback_speed,
            did_seek: false,
            request_id: Some(request.request_id.clone()),
        }
    }
}

impl ServerListener for RecordingPlaybackControlListener {
    fn on_playback_control_request(
        &self,
        request: PlaybackControlRequest,
    ) -> Option<PlaybackState> {
        let response = self.handle_request(&request);
        self.set_request(request);
        Some(response)
    }
}

#[traced_test]
#[tokio::test]
async fn test_on_playback_control_request() {
    let listener = Arc::new(RecordingPlaybackControlListener::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::PlaybackControl])),
            playback_time_range: Some((123_456_789, 234_567_890)),
            listener: Some(listener.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    let request_id = "some-id".to_string();

    let playback_request = PlaybackControlRequest {
        playback_command: PlaybackCommand::Play,
        playback_speed: 1.5,
        seek_time: Some(123_456_789),
        request_id: request_id.clone(),
    };

    client
        .send(&playback_request)
        .await
        .expect("Failed to send playback control request");

    assert_eventually(|| listener.get_request().is_some()).await;

    let stored_request = listener
        .get_request()
        .expect("Playback control request was not recorded");
    assert_eq!(stored_request, playback_request);

    // Assert that the client receives a message
    let playback_state = expect_recv!(client, ServerMessage::PlaybackState);
    assert_eq!(playback_state.status, PlaybackStatus::Playing);
    assert_eq!(playback_state.playback_speed, 1.5);
    assert_eq!(playback_state.current_time, 123_456_789);
    assert_eq!(playback_state.request_id, Some(request_id));

    let _ = server.stop();
}

#[tokio::test]
async fn test_channel_filter() {
    struct Filter;
    impl SinkChannelFilter for Filter {
        fn should_subscribe(&self, channel: &ChannelDescriptor) -> bool {
            channel.topic() == "/1"
        }
    }

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            channel_filter: Some(Arc::new(Filter)),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    let ch1 = new_channel("/1", &ctx);
    let ch2 = new_channel("/2", &ctx);

    let msg = expect_recv!(client, ServerMessage::Advertise);
    let len = msg.channels.len();
    assert_eq!(len, 1);

    client
        .send(&Subscribe::new([Subscription {
            id: 1,
            channel_id: ch1.id().into(),
        }]))
        .await
        .expect("Failed to subscribe");

    // Allow the server to process the subscriptions
    assert_eventually(|| dbg!(ch1.num_sinks()) == 1).await;

    // Channel 2 is filtered, unadvertised, and can't be subscribed to.
    client
        .send(&Subscribe::new([Subscription {
            id: 2,
            channel_id: ch2.id().into(),
        }]))
        .await
        .expect("Failed to subscribe");
    assert_eq!(
        expect_recv!(client, ServerMessage::Status),
        Status::error(format!("Unknown channel ID: {}", ch2.id()))
    );

    // Client receives message from channel 1, but not 2.
    ch1.log(b"{}");
    expect_recv!(client, ServerMessage::MessageData);

    ch2.log(b"{}");
    let result = client.recv().await;
    assert!(matches!(result, Err(WebSocketClientError::Timeout(_))));
}

#[tokio::test]
async fn test_server_info_metadata_sent_to_client() {
    let ctx = Context::new();

    let server = create_server(
        &ctx,
        ServerOptions {
            server_info: Some(hashmap! {
                "key1".into() => "val1".into(),
                "key2".into() => "val2".into(),
            }),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    let msg = expect_recv!(client, ServerMessage::ServerInfo);

    assert_eq!(
        msg.metadata,
        hashmap! {
            "fg-library".into() => get_library_identifier(),
            "key1".into() => "val1".into(),
            "key2".into() => "val2".into(),
        }
    );

    let _ = server.stop();
}

#[tokio::test]
async fn test_server_info_with_playback_control() {
    let ctx = Context::new();
    let options = ServerOptions {
        playback_time_range: Some((123, 456)),
        ..Default::default()
    };

    let server = create_server(&ctx, options);
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    let msg = expect_recv!(client, ServerMessage::ServerInfo);

    assert_eq!(
        msg.data_start_time,
        Some(SerializedTimestamp { sec: 0, nsec: 123 })
    );
    assert_eq!(
        msg.data_end_time,
        Some(SerializedTimestamp { sec: 0, nsec: 456 })
    );

    // By starting the server with a set playback_time_range, it should enable the PlaybackControl
    // capability
    assert!(
        msg.capabilities
            .contains(&ServerInfoCapability::PlaybackControl)
    );

    let _ = server.stop();
}

#[tokio::test]
async fn test_broadcast_playback_state() {
    let ctx = Context::new();
    let options = ServerOptions {
        playback_time_range: Some((123, 456)),
        ..Default::default()
    };

    let server = create_server(&ctx, options);
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");

    expect_recv!(client, ServerMessage::ServerInfo);

    let msg = PlaybackState {
        status: PlaybackStatus::Playing,
        current_time: 250,
        playback_speed: 1.0,
        did_seek: true,
        request_id: None,
    };

    server.broadcast_playback_state(msg);

    let received = expect_recv!(client, ServerMessage::PlaybackState);
    assert_eq!(received.status, PlaybackStatus::Playing);
    assert_eq!(received.current_time, 250);
    assert_eq!(received.playback_speed, 1.0);
    assert_eq!(received.request_id, None);
}

#[tokio::test]
#[should_panic]
async fn test_playback_control_without_time_range() {
    let ctx = Context::new();
    let options = ServerOptions {
        capabilities: Some(IndexSet::from([Capability::PlaybackControl])),
        playback_time_range: None,
        ..Default::default()
    };

    create_server(&ctx, options);
}

#[traced_test]
#[tokio::test]
async fn test_parameter_handler_get_responds_with_values() {
    let parameters = vec![Parameter::float64("foo", 1.0)];
    let handler = Arc::new(RecordingParameterHandler::new());
    handler.set_get_behavior(RecordingGetBehavior::Respond(parameters.clone()));

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            parameter_handler: Some(handler.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    client
        .send(&GetParameters::new(["foo", "bar"]).with_id("req-1"))
        .await
        .expect("Failed to send get parameters");

    let msg = expect_recv!(client, ServerMessage::ParameterValues);
    assert_eq!(msg.id, Some("req-1".into()));
    assert_eq!(msg.parameters, parameters);

    let captured = handler.take_parameters_get().pop().unwrap();
    assert_eq!(captured.param_names, vec!["foo", "bar"]);
    assert_eq!(captured.request_id, Some("req-1".to_string()));

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_parameter_handler_get_drop_sends_error_status() {
    let handler = Arc::new(RecordingParameterHandler::new());
    handler.set_get_behavior(RecordingGetBehavior::DropResponder);

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            parameter_handler: Some(handler.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    client
        .send(&GetParameters::new(["foo"]).with_id("req-1"))
        .await
        .expect("Failed to send get parameters");

    let status = expect_recv!(client, ServerMessage::Status);
    assert_eq!(
        status.level,
        super::ws_protocol::server::status::Level::Error
    );
    assert!(status.message.contains("failed to send a response"));

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_parameter_handler_set_echoes() {
    let handler = Arc::new(RecordingParameterHandler::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            parameter_handler: Some(handler.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut setter = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect setter");
    expect_recv!(setter, ServerMessage::ServerInfo);

    let parameters = vec![Parameter::float64("foo", 2.0)];
    setter
        .send(&SetParameters::new(parameters.clone()).with_id("set-1"))
        .await
        .expect("Failed to send set parameters");

    // Setter receives an echoed ParameterValues with the request_id (RecordingSetBehavior::Echo).
    let echo = expect_recv!(setter, ServerMessage::ParameterValues);
    assert_eq!(echo.id, Some("set-1".into()));
    assert_eq!(echo.parameters, parameters);

    let captured = handler.take_parameters_set().pop().unwrap();
    assert_eq!(captured.request_id, Some("set-1".to_string()));
    assert_eq!(captured.parameters, parameters);

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_parameter_handler_set_no_echo_without_request_id() {
    let handler = Arc::new(RecordingParameterHandler::new());

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            parameter_handler: Some(handler.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut setter = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect setter");
    expect_recv!(setter, ServerMessage::ServerInfo);

    setter
        .send(&SetParameters::new(vec![Parameter::float64("foo", 2.0)]))
        .await
        .expect("Failed to send set parameters");

    assert_eventually(|| dbg!(handler.parameters_set_len()) == 1).await;

    // No echo expected because the request had no request_id.
    server.stop().unwrap().wait().await;
    expect_recv_close!(setter);
}

#[traced_test]
#[tokio::test]
async fn test_parameter_handler_set_drop_sends_error_status() {
    let handler = Arc::new(RecordingParameterHandler::new());
    handler.set_set_behavior(RecordingSetBehavior::DropResponder);

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            parameter_handler: Some(handler.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut setter = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect setter");
    expect_recv!(setter, ServerMessage::ServerInfo);

    setter
        .send(&SetParameters::new(vec![Parameter::float64("foo", 2.0)]).with_id("set-1"))
        .await
        .expect("Failed to send set parameters");

    let status = expect_recv!(setter, ServerMessage::Status);
    assert_eq!(
        status.level,
        super::ws_protocol::server::status::Level::Error
    );
    assert!(status.message.contains("failed to send a response"));

    let _ = server.stop();
}

#[traced_test]
#[tokio::test]
async fn test_parameter_handler_takes_precedence_over_listener() {
    // Both registered. Handler should win for get/set; listener still receives sub/unsub.
    let listener = Arc::new(RecordingServerListener::new());
    let handler = Arc::new(RecordingParameterHandler::new());
    handler.set_get_behavior(RecordingGetBehavior::Respond(vec![Parameter::float64(
        "foo", 1.0,
    )]));

    let ctx = Context::new();
    let server = create_server(
        &ctx,
        ServerOptions {
            capabilities: Some(IndexSet::from([Capability::Parameters])),
            listener: Some(listener.clone()),
            parameter_handler: Some(handler.clone()),
            ..Default::default()
        },
    );
    let addr = server
        .start("127.0.0.1", 0)
        .await
        .expect("Failed to start server");

    let mut client = WebSocketClient::connect(format!("{addr}"))
        .await
        .expect("Failed to connect");
    expect_recv!(client, ServerMessage::ServerInfo);

    client
        .send(&SubscribeParameterUpdates::new(["foo"]))
        .await
        .expect("Failed to send subscribe");
    client
        .send(&GetParameters::new(["foo"]).with_id("g1"))
        .await
        .expect("Failed to send get");
    client
        .send(&SetParameters::new(vec![Parameter::float64("foo", 3.0)]).with_id("s1"))
        .await
        .expect("Failed to send set");
    client
        .send(&UnsubscribeParameterUpdates::new(["foo"]))
        .await
        .expect("Failed to send unsubscribe");

    assert_eventually(|| {
        dbg!(handler.parameters_get_len()) >= 1
            && dbg!(handler.parameters_set_len()) >= 1
            && dbg!(listener.parameters_subscribe_len()) >= 1
            && dbg!(listener.parameters_unsubscribe_len()) >= 1
    })
    .await;

    // Listener get/set methods were never invoked.
    assert_eq!(listener.take_parameters_get().len(), 0);
    assert_eq!(listener.take_parameters_set().len(), 0);

    let _ = server.stop();
}
