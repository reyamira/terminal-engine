use super::{Result, failure};
use crate::local_socket;
use serde::Serialize;
use serde_json::{Value, json};

pub(super) const SUCCESS_FRAME_OVERHEAD: usize = b"{\"ok\":true,\"result\":}\n".len();

pub(super) fn fits_response(result: &impl Serialize) -> bool {
    crate::serialization::json_size(result)
        .expect("response JSON")
        .saturating_add(SUCCESS_FRAME_OVERHEAD)
        <= local_socket::MAX_FRAME
}

pub(super) fn response_frame(result: Result<Value>) -> Vec<u8> {
    let mut value = match result {
        Ok(result) => json!({"ok":true,"result":result}),
        Err(error) => json!({"ok":false,"error":error}),
    };
    // The final newline is part of the frame limit.
    if crate::serialization::json_size(&value)
        .expect("JSON response")
        .saturating_add(1)
        > local_socket::MAX_FRAME
    {
        value = json!({"ok":false,"error":failure(
            "response_too_large",
            "The response exceeds the 1 MiB JSON-line limit. The operation may have completed; do not retry mutations.",
        )});
    }
    let mut frame = serde_json::to_vec(&value).expect("JSON response");
    frame.push(b'\n');
    frame
}
