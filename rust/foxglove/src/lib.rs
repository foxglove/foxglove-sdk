//! The official [Foxglove] SDK.
//!
//! This crate provides support for integrating with the Foxglove platform. It can be used to log
//! events to local [MCAP] files or a local visualization server that communicates with the Foxglove
//! app.
//!
//! [Foxglove]: https://docs.foxglove.dev/
//! [MCAP]: https://mcap.dev/
//!
//! # Getting started
//!
//! The easiest way to get started is to install the `foxglove` crate with default features, which
//! will allow logging messages to the Foxglove app and to an MCAP file.
//!
//! ```bash
//! cargo add foxglove
//! ```
//!
//! The following sections illustrate how to use the SDK. For a more hands-on walk-through, see
//! <https://docs.foxglove.dev/docs/sdk/example>.
//!
//! # Recording messages
//!
//! To record messages, you need to initialize either an MCAP file writer or a WebSocket server for
//! live visualization. In this example, we create an MCAP writer, and record a
//! [`Log`](`crate::messages::Log`) message on a topic called `/log`. We write one log message and
//! close the file.
//!
//! ```no_run
//! use foxglove::messages::Log;
//! use foxglove::{log, McapWriter};
//!
//! // Create a new MCAP file named 'test.mcap'.
//! let mcap = McapWriter::new()
//!     .create_new_buffered_file("test.mcap")
//!     .expect("create failed");
//!
//! log!(
//!     "/log",
//!     Log {
//!         message: "Hello, Foxglove!".to_string(),
//!         ..Default::default()
//!     }
//! );
//!
//! // Flush and close the MCAP file.
//! mcap.close().expect("close failed");
//! ```
//!
//! # Concepts
//!
//! ## Context
//!
//! A [`Context`] is the binding between channels and sinks. Each channel and sink belongs to
//! exactly one context. Sinks receive advertisements about channels on the context, and can
//! optionally subscribe to receive logged messages on those channels.
//!
//! When the context goes out of scope, its corresponding channels and sinks will be disconnected
//! from one another, and logging will stop. Attempts to log further messages on the channels will
//! elicit throttled warning messages.
//!
//! Since many applications only need a single context, the SDK provides a static default context
//! for convenience. This default context is the one used in the [example above](#getting-started).
//! If we wanted to use an explicit context instead, we'd write:
//!
//! ```no_run
//! use foxglove::messages::Log;
//! use foxglove::Context;
//!
//! // Create a new context.
//! let ctx = Context::new();
//!
//! // Create a new MCAP file named 'test.mcap'.
//! let mcap = ctx
//!     .mcap_writer()
//!     .create_new_buffered_file("test.mcap")
//!     .expect("create failed");
//!
//! // Create a new channel for the topic "/log" for `Log` messages.
//! let channel = ctx.channel_builder("/log").build();
//! channel.log(&Log {
//!     message: "Hello, Foxglove!".to_string(),
//!     ..Default::default()
//! });
//!
//! // Flush and close the MCAP file.
//! mcap.close().expect("close failed");
//! ```
//!
//! ## Channels
//!
//! A [`Channel`] gives a way to log related messages which have the same type, or [`Schema`]. Each
//! channel is instantiated with a unique "topic", or name, which is typically prefixed by a `/`. If
//! you're familiar with MCAP, it's the same concept as an [MCAP channel].
//!
//! A channel is always associated with exactly one [`Context`] throughout its lifecycle. The
//! channel remains attached to the context until it is either explicitly closed with
//! [`Channel::close`], or the context is dropped. Attempting to log a message on a closed channel
//! will elicit a throttled warning.
//!
//! [MCAP channel]: https://mcap.dev/guides/concepts#channel
//!
//! In the [example above](#getting-started), `log!` creates a `Channel<Log>` behind the scenes on
//! the first call. The example could be equivalently written as:
//!
//! ```no_run
//! use foxglove::messages::Log;
//! use foxglove::{Channel, McapWriter};
//!
//! // Create a new MCAP file named 'test.mcap'.
//! let mcap = McapWriter::new()
//!     .create_new_buffered_file("test.mcap")
//!     .expect("create failed");
//!
//! // Create a new channel for the topic "/log" for `Log` messages.
//! let channel = Channel::new("/log");
//! channel.log(&Log {
//!     message: "Hello, Foxglove!".to_string(),
//!     ..Default::default()
//! });
//!
//! // Flush and close the MCAP file.
//! mcap.close().expect("close failed");
//! ```
//!
//! `log!` can be mixed and matched with manually created channels in the default [`Context`], as
//! long as the types are exactly the same.
//!
//! ### Well-known types
//!
//! The SDK provides [structs for well-known message types](messages). These can be used in conjunction
//! with [`Channel`] for type-safe logging, which ensures at compile time that messages logged to a
//! channel all share a common schema.
//!
//! ### Custom data
//!
//! You can also define your own custom data types by implementing the [`Encode`] trait.
//!
//! The easiest way to do this is to enable the `derive` feature and derive the [`Encode`] trait,
//! which will generate a schema and allow you to log your struct to a channel. The underlying
//! serialization format is an implementation detail and may change across SDK versions.
//!
//! ```no_run
//! # #[cfg(feature = "derive")]
//! # {
//! #[derive(foxglove::Encode)]
//! struct Custom<'a> {
//!     msg: &'a str,
//!     count: u32,
//! }
//!
//! let channel = foxglove::Channel::new("/custom");
//! channel.log(&Custom {
//!     msg: "custom",
//!     count: 42,
//! });
//! # }
//! ```
//!
//! **Note:** The `Encode` derive macro is a convenience for getting data into Foxglove with
//! minimal friction. The generated schema is not designed for evolution — reordering, inserting,
//! or removing fields will silently break compatibility with previously recorded data. If you need
//! backwards-compatible schema evolution, maintain an explicit `.proto` file and implement
//! [`Encode`] manually for your generated types. See
//! [logging with protobuf schemas](https://docs.foxglove.dev/docs/sdk/logging-messages#logging-with-protobuf-schemas)
//! for an example.
//!
//! If you'd like to use JSON encoding for integration with particular tooling, you can enable the
//! `schemars` feature, which will provide a blanket [`Encode`] implementation for types that
//! implement [`Serialize`](serde::Serialize) and [`JsonSchema`][jsonschema-trait].
//!
//! [jsonschema-trait]: https://docs.rs/schemars/latest/schemars/trait.JsonSchema.html
//!
//! ### Lazy Channels
//!
//! A common pattern is to create the channels once as static variables, and then use them
//! throughout the application. But because channels do not have a const initializer, they must be
//! initialized lazily. [`LazyChannel`] and [`LazyRawChannel`] provide a convenient way to do this.
//!
//! Be careful when using this pattern. The channel will not be advertised to sinks until it is
//! initialized, which is guaranteed to happen when the channel is first used. If you need to ensure
//! the channel is initialized _before_ using it, you can use [`LazyChannel::init`].
//!
//! In this example, we create two lazy channels on the default context:
//!
//! ```
//! use foxglove::messages::SceneUpdate;
//! use foxglove::{LazyChannel, LazyRawChannel};
//!
//! static BOXES: LazyChannel<SceneUpdate> = LazyChannel::new("/boxes");
//! static MSG: LazyRawChannel = LazyRawChannel::new("/msg", "json");
//! ```
//!
//! It is also possible to bind lazy channels to an explicit [`LazyContext`]:
//!
//! ```
//! use foxglove::messages::SceneUpdate;
//! use foxglove::{LazyChannel, LazyContext, LazyRawChannel};
//!
//! static CTX: LazyContext = LazyContext::new();
//! static BOXES: LazyChannel<SceneUpdate> = CTX.channel("/boxes");
//! static MSG: LazyRawChannel = CTX.raw_channel("/msg", "json");
//! ```
//!
//! ## Sinks
//!
//! A "sink" is a destination for logged messages. If you do not configure a sink, log messages will
//! simply be dropped without being recorded. You can configure multiple sinks, and you can create
//! or destroy them dynamically at runtime.
//!
//! A sink is typically associated with exactly one [`Context`] throughout its lifecycle. Details
//! about the how the sink is registered and unregistered from the context are sink-specific.
//!
//! ### MCAP file
//!
//! Use [`McapWriter::new()`] to register a new MCAP writer. As long as the handle remains in scope,
//! events will be logged to the MCAP file. When the handle is closed or dropped, the sink will be
//! unregistered from the [`Context`], and the file will be finalized and flushed.
//!
//! ```no_run
//! let mcap = foxglove::McapWriter::new()
//!     .create_new_buffered_file("test.mcap")
//!     .expect("create failed");
//! ```
//!
//! You can override the MCAP writer's configuration using [`McapWriter::with_options`]. See
//! [`WriteOptions`](`mcap::WriteOptions`) for more detail about these parameters:
//!
//! ```no_run
//! # #[cfg(feature = "lz4")]
//! # {
//! let options = mcap::WriteOptions::default()
//!     .chunk_size(Some(1024 * 1024))
//!     .compression(Some(mcap::Compression::Lz4));
//!
//! let mcap = foxglove::McapWriter::with_options(options)
//!     .create_new_buffered_file("test.mcap")
//!     .expect("create failed");
//! # }
//! ```
//!
//! ### WebSocket server
//!
//! You can use the SDK to publish messages to the Foxglove app over a local WebSocket connection.
//!
//! Note: this requires the `websocket` feature, which is enabled by default.
//!
//! Use [`WebSocketServer::new`] to create a new WebSocket server. By default, the server
//! listens on `127.0.0.1:8765`. Once the server is configured, call [`WebSocketServer::start`] to
//! start the server, and begin accepting WebSocket connections from the Foxglove app.
//!
//! Each client that connects to the WebSocket server is its own independent sink. The sink is
//! dynamically added to the [`Context`] associated with the server when the client connects, and
//! removed from the context when the client disconnects.
//!
//! See the ["Connect" documentation][app-connect] for how to connect the Foxglove app to your
//! running server.
//!
//! Note that the server remains running until the process exits, even if the handle is dropped. Use
//! [`stop`](`WebSocketServerHandle::stop`) to shut down the server explicitly.
//!
//! [app-connect]: https://docs.foxglove.dev/docs/connecting-to-data/frameworks/custom#connect
//!
//! ```no_run
//! # #[cfg(feature = "websocket")]
//! # async fn func() {
//! let server = foxglove::WebSocketServer::new()
//!     .name("Wall-E")
//!     .bind("127.0.0.1", 9999)
//!     .start()
//!     .await
//!     .expect("Failed to start WebSocket server");
//!
//! // Log stuff here.
//!
//! server.stop().wait().await;
//! # }
//! ```
//!
//! ### Remote access gateway
//!
//! You can use the SDK to publish messages to the Foxglove app over a remote WebRTC connection,
//! using the Foxglove remote access service.
//!
//! Note: this requires the `remote-access` feature, which is not enabled by default.
//!
//! Use [`remote_access::Gateway::new`] to create a new remote access gateway. You must provide a
//! device token to authenticate with the Foxglove API; this can be set via the builder or with
//! the `FOXGLOVE_DEVICE_TOKEN` environment variable.
//!
//! Once started, the gateway connects to the Foxglove platform and makes the device available for
//! remote visualization and teleop. The gateway acts as a single sink on the [`Context`], registered
//! when the gateway starts and unregistered when it stops.
//!
//! The gateway handle can safely be dropped and the connection will continue to run. Use
//! [`stop`](`remote_access::GatewayHandle::stop`) to shut down the gateway explicitly.
//!
//! ```no_run
//! # #[cfg(feature = "remote-access")]
//! # async fn func() {
//! use foxglove::remote_access::Gateway;
//!
//! let gateway = Gateway::new()
//!     .name("R2-D2")
//!     .start()
//!     .expect("Failed to start remote access gateway");
//!
//! // Log stuff here.
//!
//! gateway.stop().await.expect("Failed to stop remote access gateway");
//! # }
//! ```
//!
//! #### Build requirements
//!
//! On Linux, the `remote-access` feature requires clang 21 or later to build. The WebRTC
//! bindings compile against the copy of libc++ bundled with the prebuilt WebRTC library, which
//! only supports recent versions of clang. Set `CC=clang CXX=clang++` with clang 21 on `PATH`; on
//! Ubuntu, clang 21 is available from [apt.llvm.org](https://apt.llvm.org). With GCC or an older
//! clang, the build fails in the `webrtc-sys` build script with an error that names the compiler
//! it found.
//!
//! On macOS, binaries that enable `remote-access` must be linked with `-ObjC`, because the
//! prebuilt WebRTC library defines Objective-C category methods that the linker otherwise drops.
//! Without it, the binary aborts at startup with an `unrecognized selector` exception. Cargo does
//! not forward a dependency's linker arguments to your binary, so add the flag to your project's
//! `.cargo/config.toml`:
//!
//! ```toml
//! [target.'cfg(target_os = "macos")']
//! rustflags = ["-C", "link-arg=-ObjC"]
//! ```
//!
//! Cargo ignores this setting when `RUSTFLAGS` is set. In that case, emit
//! `cargo:rustc-link-arg=-ObjC` from your crate's build script.
//!
//! #### NVENC hardware acceleration
//!
//! When available, NVIDIA NVENC is used to accelerate H.264 video encoding for the remote
//! access gateway. Without it, the gateway falls back to software H.264 encoding, which is
//! slower and lower quality.
//!
//! NVENC is available on Linux for x86_64, arm, and aarch64. It requires `cuda.h` to be present
//! at `/usr/local/cuda/include/cuda.h` or at $CUDA_HOME/include/cuda.h if you set `CUDA_HOME`.
//!
//! On Ubuntu you can install the headers with `apt install nvidia-cuda-toolkit` or `apt install nvidia-cuda-dev`.
//! If that places `cuda.h` at `/usr/include/cuda.h` rather than `/usr/local/cuda/include/`,
//! you will also need to set `CUDA_HOME=/usr` so the build can find it.
//!
//! You can enable the `require-cuda` feature on this crate to make it a build error if
//! `remote-access` is disabled, the target does not support NVENC, or `cuda.h` is not
//! found on a target where NVENC would be built.
//!
//! # Feature flags
//!
//! The Foxglove SDK defines the following feature flags:
//!
//! - `aws-lc-rs`: selects [aws-lc-rs] as the rustls crypto backend used for TLS. Enabled by
//!   default. Mutually exclusive with `ring`. See [Crypto backend](#crypto-backend).
//! - `chrono`: enables [chrono] conversions for [`Duration`][crate::messages::Duration] and
//!   [`Timestamp`][crate::messages::Timestamp].
//! - `derive`: enables the use of `#[derive(Encode)]` to derive the [`Encode`] trait for logging
//!   custom structs. Enabled by default.
//! - `full`: the full set of supported features, with opinionated picks for mutually exclusive
//!   choices.
//! - `lz4`: enables support for the LZ4 compression algorithm for mcap files. Enabled by default.
//! - `nalgebra-0_34`: enables conversions between [nalgebra] 0.34 types and the geometric
//!   [message types](crate::messages) [`Point2`][crate::messages::Point2],
//!   [`Point3`][crate::messages::Point3], [`Vector2`][crate::messages::Vector2],
//!   [`Vector3`][crate::messages::Vector3], [`Quaternion`][crate::messages::Quaternion], and
//!   [`Pose`][crate::messages::Pose]. Conversions into nalgebra types copy fields exactly and
//!   only produce `f64` types; use `.cast::<f32>()` for `f32`. A message quaternion converts into
//!   a `nalgebra::Quaternion` without normalization; use `UnitQuaternion::from_quaternion` or
//!   `UnitQuaternion::try_new` to build a rotation from it. Conversions from nalgebra types
//!   accept both `f32` and `f64`, and also cover `UnitQuaternion`, `Rotation3`, `Translation3`,
//!   and `Isometry3`.
//! - `remote-access`: enables the remote access gateway for live visualization and teleop via
//!   WebRTC. Requires a crypto backend; `aws-lc-rs` is enabled by default. Also enables
//!   [Draco](https://google.github.io/draco/) point-cloud compression: the
//!   [`draco`][mod@crate::draco] encoding module, and the gateway's transparent compression of
//!   `foxglove.PointCloud` channels that uses it — on by default and configurable per channel
//!   via the gateway builder. JSON- and FlatBuffer-encoded `foxglove.PointCloud` and
//!   CDR-encoded ROS 2 `sensor_msgs/msg/PointCloud2` and ROS 1 `sensor_msgs/PointCloud2`
//!   channels are supported inputs too.
//! - `require-cuda`: opts into a build-time check that `cuda.h` is present on targets where
//!   webrtc-sys would build NVENC support. Requires `remote-access` to also be enabled.
//!   See [NVENC hardware acceleration](#nvenc-hardware-acceleration).
//! - `ring`: selects [ring] as the rustls crypto backend used for TLS. Alternative to
//!   `aws-lc-rs`; mutually exclusive with it. See [Crypto backend](#crypto-backend).
//! - `schemars`: provides a blanket implementation of the [`Encode`] trait for types that
//!   implement [`Serialize`](serde::Serialize) and [`JsonSchema`][jsonschema-trait].
//! - `serde`: derives [`Serialize`](serde::Serialize) and [`Deserialize`](serde::Deserialize) for
//!   all [message types](crate::messages).
//! - `unstable`: features which are under active development and likely to change in an upcoming
//!   version.
//! - `websocket`: enables the WebSocket server and client for live visualization. Enabled by
//!   default.
//! - `websocket-tls`: enables TLS (`wss://`) for the WebSocket server via
//!   `WebSocketServer::tls`. Requires `websocket` and a crypto backend; see
//!   [Crypto backend](#crypto-backend).
//! - `zstd`: enables support for the zstd compression algorithm for mcap files. Enabled by
//!   default.
//!
//! If you do not require WebSocket features, you can disable that flag to reduce the
//! compiled size of the SDK.
//!
//! ## Crypto backend
//!
//! The `remote-access` and `websocket-tls` features rely on [rustls] for TLS, which requires
//! a crypto provider to be installed as the process-wide default. The `aws-lc-rs` and `ring`
//! crate features select which backend Foxglove installs and are **mutually exclusive**:
//! enabling both is a compile error. `aws-lc-rs` is in the default feature set, so opting
//! into TLS with default features just works:
//!
//! ```toml
//! foxglove = { version = "...", features = ["remote-access"] }
//! ```
//!
//! [ring] is offered as an alternative for targets where building aws-lc-sys is impractical
//! (e.g. the iOS simulator). To use it, disable default features and select `ring` explicitly:
//!
//! ```toml
//! foxglove = { version = "...", default-features = false, features = ["remote-access", "ring", ...] }
//! ```
//!
//! Foxglove installs the selected provider before opening any TLS connections. Applications
//! that want to install a different provider should call
//! [`rustls::crypto::CryptoProvider::install_default`] themselves before any Foxglove TLS code
//! runs.
//!
//! [aws-lc-rs]: https://github.com/aws/aws-lc-rs
//! [ring]: https://github.com/briansmith/ring
//! [rustls]: https://github.com/rustls/rustls
//!
//! # Requirements
//!
//! With the `websocket` or `remote-access` features, the Foxglove SDK depends on [tokio]
//! as its async runtime. Refer to the tokio documentation for more information about how to
//! configure your application to use tokio.
//!
//! [chrono]: https://docs.rs/chrono/latest/chrono/
//! [nalgebra]: https://docs.rs/nalgebra/0.34/nalgebra/
//! [tokio]: https://docs.rs/tokio/latest/tokio/

#![warn(missing_docs)]
#![cfg_attr(docsrs, feature(doc_cfg))]

use thiserror::Error;

mod app_url;
mod channel;
mod channel_builder;
mod context;
pub mod convert;
mod decode;
mod encode;
pub mod library_version;
#[doc(hidden)]
pub mod log_macro;
mod log_sink_set;
mod mcap_writer;
pub mod messages;
#[cfg(feature = "nalgebra-0_34")]
mod messages_nalgebra;
mod messages_wkt;
mod metadata;
#[doc(hidden)]
#[cfg(feature = "derive")]
pub mod protobuf;
mod schema;

/// Deprecated: Use [`messages`] instead.
#[deprecated(since = "0.21.0", note = "Use foxglove::messages instead.")]
pub mod schemas {
    pub use crate::messages::*;
}
mod sink;
mod sink_channel_filter;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod testutil;
mod throttler;
mod time;

#[cfg(feature = "stream")]
pub mod stream;

#[cfg(any(feature = "data_provider", feature = "remote_data_loader_backend"))]
pub mod remote_data_loader_backend;
#[cfg(feature = "data_provider")]
// Alias for backward compatibility
pub use remote_data_loader_backend as data_provider;

#[cfg(feature = "img2yuv-core")]
#[allow(unused)]
mod img2yuv;

// `remote-access` implies `img2yuv` today, but the point-cloud decoders must keep these
// wire helpers even if the video pipeline is ever carved out of remote access.
#[cfg(any(feature = "img2yuv-ros1", feature = "remote-access"))]
mod ros1;
#[cfg(any(feature = "img2yuv-ros2", feature = "remote-access"))]
mod ros2;

#[cfg(feature = "remote-access")]
pub mod draco;

pub use app_url::AppUrl;
// Re-export bytes crate for convenience when implementing the `Encode` trait
pub use bytes;
pub use channel::{Channel, ChannelDescriptor, ChannelId, LazyChannel, LazyRawChannel, RawChannel};
pub use channel_builder::ChannelBuilder;
pub use context::{Context, LazyContext};
#[doc(hidden)]
pub use decode::Decode;
pub use encode::Encode;
pub use mcap_writer::{
    McapAttachment, McapCompression, McapWriteOptions, McapWriter, McapWriterHandle,
};
pub use metadata::{Metadata, PartialMetadata, ToUnixNanos};
pub use schema::Schema;
pub use sink::{Sink, SinkId};
pub use sink_channel_filter::SinkChannelFilter;
pub use std::collections::BTreeMap;
pub(crate) use time::nanoseconds_since_epoch;

// Common dependencies for remote-access & WebSocket, with docsrs attributes to ensure that the
// feature gate badges in docs.rs render as the public features, as opposed to _remote-common. This
// is only needed for modules that contain types which are publicly re-exported (Parameter,
// Service, etc.).
#[doc(hidden)]
#[cfg(all(feature = "_remote-common", feature = "_protocol"))]
pub mod protocol;
#[cfg(all(feature = "_remote-common", not(feature = "_protocol")))]
mod protocol;
#[cfg(feature = "_remote-common")]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "remote-access", feature = "websocket")))
)]
pub mod remote_common;
#[cfg(any(feature = "_remote-common", feature = "sysinfo"))]
mod runtime;
#[cfg(any(feature = "_remote-common", feature = "sysinfo"))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(feature = "remote-access", feature = "websocket", feature = "sysinfo")))
)]
pub use runtime::shutdown_runtime;

#[cfg(any(feature = "websocket-tls", feature = "remote-access"))]
mod crypto;

#[cfg(feature = "remote-access")]
mod api_client;
#[cfg(feature = "remote-access")]
pub mod remote_access;

#[cfg(feature = "sysinfo")]
pub mod system_info;

#[cfg(feature = "websocket")]
pub mod websocket;
#[cfg(feature = "websocket")]
mod websocket_server;
#[doc(hidden)]
#[cfg(feature = "websocket")]
pub use websocket::ws_protocol;
#[cfg(feature = "websocket")]
pub use websocket_server::{WebSocketServer, WebSocketServerHandle};

#[doc(hidden)]
#[cfg(feature = "derive")]
pub use foxglove_derive::Encode;
#[doc(hidden)]
#[cfg(feature = "derive")]
pub use prost_types;

/// An error type for errors generated by this crate.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum FoxgloveError {
    /// An unspecified error.
    #[error("{0}")]
    Unspecified(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
    /// A value or argument is invalid.
    #[error("Value or argument is invalid: {0}")]
    ValueError(String),
    /// A UTF-8 error.
    #[error("{0}")]
    Utf8Error(String),
    /// The sink dropped a message because it is closed.
    #[error("Sink closed")]
    SinkClosed,
    /// A schema is required.
    #[error("Schema is required")]
    SchemaRequired,
    /// A message encoding is required.
    #[error("Message encoding is required")]
    MessageEncodingRequired,
    /// The server was already started.
    #[error("Server already started")]
    ServerAlreadyStarted,
    /// Failed to bind to the specified host and port.
    #[error("Failed to bind port: {0}")]
    Bind(std::io::Error),
    /// A service with the same name is already registered.
    #[error("Service {0} has already been registered")]
    DuplicateService(String),
    /// Neither the service nor the server declared supported encodings.
    #[error("Neither service {0} nor the server declared a supported request encoding")]
    MissingRequestEncoding(String),
    /// Services are not supported on this server instance.
    #[error("Services are not supported on this server instance")]
    ServicesNotSupported,
    /// Connection graph is not supported on this server instance.
    #[error("Connection graph is not supported on this server instance")]
    ConnectionGraphNotSupported,
    /// An I/O error.
    #[error(transparent)]
    IoError(#[from] std::io::Error),
    /// An error related to MCAP writing.
    #[error("MCAP error: {0}")]
    McapError(#[from] mcap::McapError),
    /// An error occurred while encoding a message.
    #[error("Encoding error: {0}")]
    EncodeError(String),
    /// An error related to configuration
    #[error("Configuration error: {0}")]
    ConfigurationError(String),
}

impl From<convert::RangeError> for FoxgloveError {
    fn from(err: convert::RangeError) -> Self {
        FoxgloveError::ValueError(err.to_string())
    }
}

impl From<std::string::FromUtf8Error> for FoxgloveError {
    fn from(err: std::string::FromUtf8Error) -> Self {
        FoxgloveError::Utf8Error(err.to_string())
    }
}

impl From<std::str::Utf8Error> for FoxgloveError {
    fn from(err: std::str::Utf8Error) -> Self {
        FoxgloveError::Utf8Error(err.to_string())
    }
}
