use super::{Result, failure};
use crate::local_socket;
use serde::Serialize;
use serde_json::{Value, json};

pub(super) const SUCCESS_FRAME_OVERHEAD: usize = b"{\"ok\":true,\"result\":}\n".len();

pub(super) struct CountBytes(pub(super) usize);
impl std::io::Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn fits_response(result: &impl Serialize) -> bool {
    let mut counter = CountBytes(SUCCESS_FRAME_OVERHEAD);
    serde_json::to_writer(&mut counter, result).expect("response JSON");
    counter.0 <= local_socket::MAX_FRAME
}

pub(super) fn response_frame(result: Result<Value>) -> Vec<u8> {
    let mut value = match result {
        Ok(result) => json!({"ok":true,"result":result}),
        Err(error) => json!({"ok":false,"error":error}),
    };
    let mut counter = CountBytes(1); // The final newline is part of the frame limit.
    serde_json::to_writer(&mut counter, &value).expect("JSON response");
    if counter.0 > local_socket::MAX_FRAME {
        value = json!({"ok":false,"error":failure(
            "response_too_large",
            "The response exceeds the 1 MiB JSON-line limit. The operation may have completed; do not retry mutations.",
        )});
    }
    let mut frame = serde_json::to_vec(&value).expect("JSON response");
    frame.push(b'\n');
    frame
}
