use std::{pin::pin, sync::Arc};

use crate::{
    CircleAnnotation, FoxgloveError, FoxglovePointsAnnotationType, FoxgloveString,
    FoxgloveTimestamp, ImageAnnotations, KeyValuePair, Point2, PointsAnnotation, TextAnnotation,
    arena::{Arena, BorrowToNative},
    channel::{
        FoxgloveCustomWriter, FoxgloveMcapOptions, foxglove_mcap_close, foxglove_mcap_open,
        foxglove_mcap_options_default,
    },
    channel_descriptor::FoxgloveChannelDescriptor,
    generated_types::{Color, Point3, Pose, Quaternion, TriangleListPrimitive, Vector3},
};
use foxglove::messages::TriangleListPrimitive as NativeTriangleListPrimitive;
use std::ffi::{c_char, c_int, c_void};

#[test]
fn test_foxglove_string_as_utf8_str() {
    let string = FoxgloveString {
        data: c"test".as_ptr(),
        len: 4,
    };
    let utf8_str = unsafe { string.as_utf8_str() };
    assert_eq!(utf8_str, Ok("test"));

    let string = FoxgloveString {
        data: c"💖".as_ptr(),
        len: 4,
    };
    let utf8_str = unsafe { string.as_utf8_str() };
    assert_eq!(utf8_str, Ok("💖"));
}

#[test]
fn test_triangle_list_primitive_borrow_to_native() {
    let reference = NativeTriangleListPrimitive {
        pose: Some(foxglove::messages::Pose {
            position: Some(foxglove::messages::Vector3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            }),
            orientation: Some(foxglove::messages::Quaternion {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                w: 1.0,
            }),
        }),
        points: vec![
            foxglove::messages::Point3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            foxglove::messages::Point3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
            foxglove::messages::Point3 {
                x: 0.0,
                y: 1.0,
                z: 0.0,
            },
        ],
        color: Some(foxglove::messages::Color {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        }),
        colors: vec![
            foxglove::messages::Color {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            foxglove::messages::Color {
                r: 0.0,
                g: 1.0,
                b: 1.0,
                a: 0.0,
            },
        ],
        indices: vec![0, 1, 2],
    };

    let pose = Pose {
        position: &Vector3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        },
        orientation: &Quaternion {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
    };

    let points = [
        Point3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        Point3 {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        },
        Point3 {
            x: 0.0,
            y: 1.0,
            z: 0.0,
        },
    ];

    let color = Color {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    let colors = [
        Color {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        },
        Color {
            r: 0.0,
            g: 1.0,
            b: 1.0,
            a: 0.0,
        },
    ];

    let indices = [0, 1, 2];
    let c_type = TriangleListPrimitive {
        pose: &raw const pose,
        points: points.as_ptr(),
        points_count: points.len(),
        color: &raw const color,
        colors: colors.as_ptr(),
        colors_count: colors.len(),
        indices: indices.as_ptr(),
        indices_count: indices.len(),
    };

    let mut arena = pin!(Arena::new());
    let arena_pin = arena.as_mut();
    let borrowed = unsafe { c_type.borrow_to_native(arena_pin).unwrap() };

    assert_eq!(*borrowed, reference);
}

#[test]
fn test_image_annotations_borrow_to_native() {
    // Create reference native ImageAnnotations struct
    let reference = foxglove::messages::ImageAnnotations {
        circles: vec![foxglove::messages::CircleAnnotation {
            timestamp: Some(foxglove::messages::Timestamp::new(1000000000, 500000000)),
            position: Some(foxglove::messages::Point2 { x: 10.0, y: 20.0 }),
            diameter: 15.0,
            thickness: 2.0,
            fill_color: Some(foxglove::messages::Color {
                r: 1.0,
                g: 0.5,
                b: 0.3,
                a: 0.8,
            }),
            outline_color: Some(foxglove::messages::Color {
                r: 0.1,
                g: 0.2,
                b: 0.9,
                a: 1.0,
            }),
            metadata: vec![
                foxglove::messages::KeyValuePair {
                    key: "label".to_string(),
                    value: "obstacle".to_string(),
                },
                foxglove::messages::KeyValuePair {
                    key: "confidence".to_string(),
                    value: "0.95".to_string(),
                },
            ],
        }],
        points: vec![foxglove::messages::PointsAnnotation {
            timestamp: Some(foxglove::messages::Timestamp::new(1000000000, 500000000)),
            r#type: foxglove::messages::points_annotation::Type::LineStrip as i32,
            points: vec![
                foxglove::messages::Point2 { x: 5.0, y: 10.0 },
                foxglove::messages::Point2 { x: 15.0, y: 25.0 },
                foxglove::messages::Point2 { x: 30.0, y: 15.0 },
            ],
            outline_color: Some(foxglove::messages::Color {
                r: 0.8,
                g: 0.2,
                b: 0.3,
                a: 1.0,
            }),
            outline_colors: vec![foxglove::messages::Color {
                r: 0.9,
                g: 0.1,
                b: 0.2,
                a: 1.0,
            }],
            fill_color: Some(foxglove::messages::Color {
                r: 0.2,
                g: 0.8,
                b: 0.3,
                a: 0.5,
            }),
            thickness: 3.0,
            metadata: vec![],
        }],
        texts: vec![foxglove::messages::TextAnnotation {
            timestamp: Some(foxglove::messages::Timestamp::new(1000000000, 500000000)),
            position: Some(foxglove::messages::Point2 { x: 50.0, y: 60.0 }),
            text: "Sample text".to_string(),
            font_size: 14.0,
            text_color: Some(foxglove::messages::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            }),
            background_color: Some(foxglove::messages::Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.7,
            }),
            metadata: vec![],
        }],
        metadata: vec![],
        timestamp: None,
    };

    // Create the timestamp value
    let timestamp = FoxgloveTimestamp {
        sec: 1000000000,
        nsec: 500000000,
    };

    // Create circle annotation
    let circle_position = Point2 { x: 10.0, y: 20.0 };

    let circle_fill_color = Color {
        r: 1.0,
        g: 0.5,
        b: 0.3,
        a: 0.8,
    };

    let circle_outline_color = Color {
        r: 0.1,
        g: 0.2,
        b: 0.9,
        a: 1.0,
    };

    let label_key = "label";
    let label_value = "obstacle";
    let confidence_key = "confidence";
    let confidence_value = "0.95";
    let circle_metadata = [
        KeyValuePair {
            key: FoxgloveString {
                data: label_key.as_ptr() as *const c_char,
                len: label_key.len(),
            },
            value: FoxgloveString {
                data: label_value.as_ptr() as *const c_char,
                len: label_value.len(),
            },
        },
        KeyValuePair {
            key: FoxgloveString {
                data: confidence_key.as_ptr() as *const c_char,
                len: confidence_key.len(),
            },
            value: FoxgloveString {
                data: confidence_value.as_ptr() as *const c_char,
                len: confidence_value.len(),
            },
        },
    ];

    let circle = CircleAnnotation {
        timestamp: &raw const timestamp,
        position: &raw const circle_position,
        diameter: 15.0,
        thickness: 2.0,
        fill_color: &raw const circle_fill_color,
        outline_color: &raw const circle_outline_color,
        metadata: circle_metadata.as_ptr(),
        metadata_count: circle_metadata.len(),
    };

    // Create points annotation
    let points_positions = [
        Point2 { x: 5.0, y: 10.0 },
        Point2 { x: 15.0, y: 25.0 },
        Point2 { x: 30.0, y: 15.0 },
    ];

    let points_outline_color = Color {
        r: 0.8,
        g: 0.2,
        b: 0.3,
        a: 1.0,
    };

    let points_outline_colors = [Color {
        r: 0.9,
        g: 0.1,
        b: 0.2,
        a: 1.0,
    }];

    let points_fill_color = Color {
        r: 0.2,
        g: 0.8,
        b: 0.3,
        a: 0.5,
    };

    let points = PointsAnnotation {
        timestamp: &raw const timestamp,
        r#type: FoxglovePointsAnnotationType::LineStrip,
        points: points_positions.as_ptr(),
        points_count: points_positions.len(),
        outline_color: &raw const points_outline_color,
        outline_colors: points_outline_colors.as_ptr(),
        outline_colors_count: points_outline_colors.len(),
        fill_color: &raw const points_fill_color,
        thickness: 3.0,
        metadata: std::ptr::null(),
        metadata_count: 0,
    };

    // Create text annotation
    let text_position = Point2 { x: 50.0, y: 60.0 };

    let text_color = Color {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    let background_color = Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 0.7,
    };

    // Convert "Sample text" to FoxgloveString
    let sample_text = "Sample text";
    let text = FoxgloveString {
        data: sample_text.as_ptr() as *const c_char,
        len: sample_text.len(),
    };

    let text_annotation = TextAnnotation {
        timestamp: &raw const timestamp,
        position: &raw const text_position,
        text,
        font_size: 14.0,
        text_color: &raw const text_color,
        background_color: &raw const background_color,
        metadata: std::ptr::null(),
        metadata_count: 0,
    };

    // Create ImageAnnotations struct
    let circles = [circle];
    let points_arr = [points];
    let texts = [text_annotation];

    let c_type = ImageAnnotations {
        circles: circles.as_ptr(),
        circles_count: circles.len(),
        points: points_arr.as_ptr(),
        points_count: points_arr.len(),
        texts: texts.as_ptr(),
        texts_count: texts.len(),
        metadata: std::ptr::null(),
        metadata_count: 0,
        timestamp: std::ptr::null(),
    };

    let mut arena = pin!(Arena::new());
    let arena_pin = arena.as_mut();
    let borrowed = unsafe { c_type.borrow_to_native(arena_pin).unwrap() };

    assert_eq!(*borrowed, reference);
}

/// Verify that `foxglove_mcap_options_default()` produces `WriteOptions` matching
/// `mcap::WriteOptions::default()`, since the upstream fields are private and
/// our defaults are hardcoded.
#[test]
fn test_mcap_options_default_matches_write_options() {
    let c_defaults = crate::channel::foxglove_mcap_options_default();
    // Safety: the default struct contains valid (empty) strings.
    let converted = unsafe { c_defaults.to_write_options() }.expect("to_write_options failed");
    let canonical = mcap::WriteOptions::default();
    assert_eq!(
        format!("{converted:?}"),
        format!("{canonical:?}"),
        "FoxgloveMcapOptions defaults diverge from mcap::WriteOptions::default(). \
         Update foxglove_mcap_options_default() in channel.rs to match."
    );
}

/// Verify that `sink_channel_filter` applies when writing to a custom writer, as it does when
/// writing to a file.
#[test]
fn test_mcap_custom_writer_applies_channel_filter() {
    unsafe extern "C" fn write(
        context: *mut c_void,
        data: *const u8,
        len: usize,
        _error: *mut i32,
    ) -> usize {
        // Safety: the context is the `Vec<u8>` below, which outlives the writer.
        let output = unsafe { &mut *context.cast::<Vec<u8>>() };
        // Safety: the writer passes a valid buffer of `len` bytes.
        output.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
        len
    }

    unsafe extern "C" fn flush(_context: *mut c_void) -> i32 {
        0
    }

    // With `disable_seeking`, this is only used to query the current position.
    unsafe extern "C" fn seek(
        context: *mut c_void,
        _pos: i64,
        _whence: c_int,
        new_pos: *mut u64,
    ) -> i32 {
        // Safety: the context is the `Vec<u8>` below, and `new_pos` is a valid out pointer.
        unsafe { *new_pos = (*context.cast::<Vec<u8>>()).len() as u64 };
        0
    }

    unsafe extern "C" fn is_topic_1(
        _context: *const c_void,
        channel: *const FoxgloveChannelDescriptor,
    ) -> bool {
        // Safety: the descriptor is valid for the duration of the callback.
        unsafe { &*channel }.0.topic() == "/1"
    }

    let context = foxglove::Context::new();
    let mut output: Vec<u8> = Vec::new();
    let custom_writer = FoxgloveCustomWriter {
        context: (&raw mut output).cast(),
        write_fn: Some(write),
        flush_fn: Some(flush),
        seek_fn: Some(seek),
    };
    let options = FoxgloveMcapOptions {
        context: Arc::as_ptr(&context),
        custom_writer: &raw const custom_writer,
        disable_seeking: true,
        sink_channel_filter: Some(is_topic_1),
        ..foxglove_mcap_options_default()
    };

    let mut writer = std::ptr::null_mut();
    // Safety: `options` and everything it points to outlive the writer.
    let error = unsafe { foxglove_mcap_open(&options, &raw mut writer) };
    assert_eq!(error, FoxgloveError::Ok);

    for topic in ["/1", "/2"] {
        let channel = context
            .channel_builder(topic)
            .message_encoding("json")
            .build_raw()
            .expect("failed to create channel");
        channel.log(b"{}");
    }

    // Safety: `writer` was created by `foxglove_mcap_open` and is closed only once.
    let error = unsafe { foxglove_mcap_close(writer.as_mut()) };
    assert_eq!(error, FoxgloveError::Ok);

    let topics: Vec<String> = mcap::MessageStream::new(&output)
        .expect("failed to read mcap")
        .map(|msg| msg.expect("failed to read message").channel.topic.clone())
        .collect();
    assert_eq!(topics, ["/1"]);
}
