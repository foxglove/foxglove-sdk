use std::sync::Once;

use log::{Level, LevelFilter, Log, Metadata};

/// Log target of the bundled WebRTC library.
const LIBWEBRTC_TARGET: &str = "libwebrtc";

/// Logging level for the Foxglove SDK.
///
/// Used with `foxglove_set_log_level`.
#[repr(u8)]
pub enum FoxgloveLoggingLevel {
    Off = 0,
    Debug = 1,
    Info = 2,
    Warn = 3,
    Error = 4,
}

impl From<FoxgloveLoggingLevel> for LevelFilter {
    fn from(level: FoxgloveLoggingLevel) -> Self {
        match level {
            FoxgloveLoggingLevel::Off => LevelFilter::Off,
            FoxgloveLoggingLevel::Debug => LevelFilter::Debug,
            FoxgloveLoggingLevel::Info => LevelFilter::Info,
            FoxgloveLoggingLevel::Warn => LevelFilter::Warn,
            FoxgloveLoggingLevel::Error => LevelFilter::Error,
        }
    }
}

/// Initialize SDK logging with the given severity level.
///
/// The SDK logs to stderr. Messages from the SDK below the given level are not logged. Messages
/// from its dependencies are logged at warning level or the given level, whichever is quieter,
/// except for the bundled WebRTC library (target "libwebrtc"), which logs errors at most.
///
/// This function should be called before other Foxglove initialization to capture output from all
/// components. Subsequent calls will have no effect.
///
/// The FOXGLOVE_LOG_LEVEL environment variable takes precedence over the given level. It accepts
/// the same directives as env_logger's RUST_LOG, e.g. "debug" or "foxglove=debug,libwebrtc=warn".
/// libwebrtc stays at error level unless a directive names it.
///
/// Log styles (colors) may be configured with the FOXGLOVE_LOG_STYLE environment variable "never",
/// "always", or "auto" (default).
///
/// This is thread-safe, but only the first call to this function will have an effect.
#[unsafe(no_mangle)]
pub extern "C" fn foxglove_set_log_level(level: FoxgloveLoggingLevel) {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let filters = std::env::var("FOXGLOVE_LOG_LEVEL").ok();
        let mut builder = logger_builder(level.into(), filters.as_deref());
        if let Ok(style) = std::env::var("FOXGLOVE_LOG_STYLE") {
            builder.parse_write_style(&style);
        }
        builder.target(env_logger::Target::Stderr).init();
    });
}

/// Builds the logger's filters.
///
/// Explicit `filters` replace `level`, and are applied on top of the defaults for dependencies.
fn logger_builder(level: LevelFilter, filters: Option<&str>) -> env_logger::Builder {
    let mut builder = env_logger::Builder::new();
    // libwebrtc warns routinely during connection setup, so it logs at most errors, and no more
    // than the requested level. A directive naming libwebrtc overrides this.
    match filters {
        Some(filters) => {
            let libwebrtc_level = enabled_level(
                &env_logger::Builder::new()
                    .filter_level(LevelFilter::Warn)
                    .parse_filters(filters)
                    .build(),
                LIBWEBRTC_TARGET,
            );
            builder
                .filter_level(LevelFilter::Warn)
                .filter_module(LIBWEBRTC_TARGET, libwebrtc_level.min(LevelFilter::Error))
                .parse_filters(filters);
        }
        None => {
            builder
                .filter_level(level.min(LevelFilter::Warn))
                .filter_module(LIBWEBRTC_TARGET, level.min(LevelFilter::Error))
                .filter_module("foxglove", level);
        }
    }
    builder
}

/// Returns the most verbose level that `logger` enables for `target`.
fn enabled_level(logger: &env_logger::Logger, target: &str) -> LevelFilter {
    [
        Level::Trace,
        Level::Debug,
        Level::Info,
        Level::Warn,
        Level::Error,
    ]
    .into_iter()
    .find(|&level| logger.enabled(&Metadata::builder().target(target).level(level).build()))
    .map_or(LevelFilter::Off, |level| level.to_level_filter())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_foxglove_set_log_level_called_twice() {
        // env_logger panics if initialized twice; ensure we don't
        foxglove_set_log_level(FoxgloveLoggingLevel::Info);
        foxglove_set_log_level(FoxgloveLoggingLevel::Debug);
    }

    /// Returns the most verbose level enabled for each of foxglove, livekit and libwebrtc.
    fn enabled_levels(level: LevelFilter, filters: Option<&str>) -> [LevelFilter; 3] {
        let logger = logger_builder(level, filters).build();
        ["foxglove::remote_access", "livekit", "libwebrtc"]
            .map(|target| enabled_level(&logger, target))
    }

    #[test]
    fn test_logger_filters() {
        use LevelFilter::{Debug, Error, Info, Off, Warn};
        assert_eq!(enabled_levels(Info, None), [Info, Warn, Error]);
        assert_eq!(enabled_levels(Debug, None), [Debug, Warn, Error]);
        assert_eq!(enabled_levels(Error, None), [Error, Error, Error]);
        assert_eq!(enabled_levels(Off, None), [Off, Off, Off]);
        // Explicit filters replace the level.
        assert_eq!(enabled_levels(Error, Some("debug")), [Debug, Debug, Error]);
        assert_eq!(
            enabled_levels(Error, Some("foxglove=debug")),
            [Debug, Warn, Error]
        );
        assert_eq!(
            enabled_levels(Error, Some("libwebrtc=warn")),
            [Warn, Warn, Warn]
        );
        assert_eq!(enabled_levels(Debug, Some("off")), [Off, Off, Off]);
        assert_eq!(
            enabled_levels(Debug, Some("off,libwebrtc=warn")),
            [Off, Off, Warn]
        );
    }
}
