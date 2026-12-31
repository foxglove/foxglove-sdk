use foxglove::FoxgloveError;
use foxglove::bytes::Bytes;
use std::mem::ManuallyDrop;

#[cfg(not(target_family = "wasm"))]
use std::collections::HashMap;

#[cfg(not(target_family = "wasm"))]
use crate::FoxgloveKeyValue;

/// Create a borrowed Bytes from a raw pointer and length.
///
/// # Safety
///
/// If len > 0, the pointer must be a valid pointer to len bytes.
///
/// The returned Bytes has a static lifetime, but only lives as long as the input data.
/// It's up to the programmer to manage the lifetimes.
pub(crate) unsafe fn bytes_from_raw(ptr: *const u8, len: usize) -> ManuallyDrop<Bytes> {
    if len == 0 {
        return ManuallyDrop::new(Bytes::new());
    }
    unsafe { ManuallyDrop::new(Bytes::from_static(std::slice::from_raw_parts(ptr, len))) }
}

/// Create a borrowed String from a raw pointer and length.
///
/// Returns an error if the bytes are not valid UTF-8.
///
/// # Safety
///
/// If len > 0, the pointer must be a valid pointer to len bytes.
///
/// The returned String must never be dropped as a String.
pub(crate) unsafe fn string_from_raw(
    ptr: *const u8,
    len: usize,
    field_name: &str,
) -> Result<ManuallyDrop<String>, FoxgloveError> {
    if len == 0 {
        return Ok(ManuallyDrop::new(String::new()));
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let s = std::str::from_utf8(bytes)
        .map_err(|e| FoxgloveError::Utf8Error(format!("{field_name} invalid: {e}")))?;
    // The native message types hold `String`, so return a String that borrows the caller's
    // buffer. ManuallyDrop keeps it from being freed.
    Ok(ManuallyDrop::new(unsafe {
        String::from_raw_parts(s.as_ptr().cast_mut(), s.len(), s.len())
    }))
}

/// Create a borrowed vec from a raw pointer and length.
///
/// # Safety
///
/// If len > 0, the pointer must be a valid pointer to len elements.
///
/// The returned Vec must never be dropped as a Vec.
pub(crate) unsafe fn vec_from_raw<T>(ptr: *const T, len: usize) -> ManuallyDrop<Vec<T>> {
    if len == 0 {
        return ManuallyDrop::new(Vec::new());
    }
    unsafe { ManuallyDrop::new(Vec::from_raw_parts(ptr as *mut _, len, len)) }
}

/// Parse a C array of [`FoxgloveKeyValue`] into a `HashMap<String, String>`.
///
/// # Safety
///
/// If `count > 0`, `ptr` must be a valid pointer to `count` initialized elements. Each key
/// and value must contain valid UTF-8.
#[cfg(not(target_family = "wasm"))]
pub(crate) unsafe fn parse_key_value_array(
    ptr: *const FoxgloveKeyValue,
    count: usize,
    field_name: &str,
) -> Result<HashMap<String, String>, FoxgloveError> {
    if ptr.is_null() {
        return Err(FoxgloveError::ValueError(format!("{field_name} is null")));
    }
    let mut map = HashMap::with_capacity(count);
    for i in 0..count {
        let kv = unsafe { &*ptr.add(i) };
        if kv.key.data.is_null() || kv.value.data.is_null() {
            return Err(FoxgloveError::ValueError(format!(
                "null key or value in {field_name}"
            )));
        }
        let key = unsafe { kv.key.as_utf8_str() }?;
        let value = unsafe { kv.value.as_utf8_str() }?;
        map.insert(key.to_string(), value.to_string());
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    mod string_from_raw {
        use super::*;

        #[test]
        fn borrows_valid_utf8() {
            let src = String::from("héllo");
            let s = unsafe { string_from_raw(src.as_ptr(), src.len(), "field") }.unwrap();
            assert_eq!(s.as_str(), "héllo");
            // The result borrows the caller's buffer.
            assert_eq!(s.as_ptr(), src.as_ptr());
        }

        #[test]
        fn empty() {
            let s = unsafe { string_from_raw(std::ptr::null(), 0, "field") }.unwrap();
            assert_eq!(s.as_str(), "");
        }

        #[test]
        fn invalid_utf8_in_stack_buffer_returns_error() {
            // Not heap memory, like the small-string buffer of a short std::string.
            let mut buf = [b'x'; 16];
            buf[15] = 0xef;
            let err = unsafe { string_from_raw(buf.as_ptr(), buf.len(), "field") }.unwrap_err();
            assert!(
                matches!(err, FoxgloveError::Utf8Error(ref msg) if msg.starts_with("field invalid"))
            );
            assert_eq!(&buf[..15], &[b'x'; 15]);
            assert_eq!(buf[15], 0xef);
        }

        #[test]
        fn invalid_utf8_in_heap_buffer_returns_error() {
            let mut buf = vec![b'x'; 251].into_boxed_slice();
            buf[250] = 0xef;
            let err = unsafe { string_from_raw(buf.as_ptr(), buf.len(), "field") }.unwrap_err();
            assert!(matches!(err, FoxgloveError::Utf8Error(_)));
            assert!(buf[..250].iter().all(|&b| b == b'x'));
            assert_eq!(buf[250], 0xef);
        }
    }
}
