//! Typed physical-key input. Encoding belongs to the live host terminal.

pub use terminal_engine::{KeyAction, KeyInput, PhysicalKey};

use crate::{Client, Error, InputStatus, Request, Response, Result, Uuid};

impl Client {
    /// Encode and submit once with the host terminal's current input modes.
    /// Use a fresh ID for each intentional key. After uncertainty, query `Request::Receipt`.
    /// This requires an attachment and its writer lease; it never claims or replays input.
    pub async fn key(&self, id: Uuid, event: KeyInput) -> Result<InputStatus> {
        key_status(self.call(Request::Key { id, event }).await?)
    }
}

#[cfg(feature = "device")]
impl crate::device::DeviceClient {
    /// Submit one typed key under this application's session grant and writer lease.
    /// Use a fresh ID for each intentional key. After uncertainty, query `receipt`.
    pub async fn key(
        &self,
        host: crate::EndpointId,
        session: crate::SessionId,
        id: Uuid,
        event: KeyInput,
    ) -> Result<InputStatus> {
        key_status(
            self.remote(host, Some(session), Request::Key { id, event })
                .await?,
        )
    }
}

fn key_status(response: Response) -> Result<InputStatus> {
    if let Response::Input(status @ InputStatus::Accepted { receipt, delivery }) = response
        && receipt
            .end
            .checked_sub(receipt.start)
            .is_some_and(|accepted| {
                accepted <= crate::MAX_INPUT as u64
                    && delivery.accepted_bytes == accepted
                    && delivery.delivered_bytes <= accepted
            })
    {
        return Ok(status);
    }
    Err(Error::Invalid("unexpected key input response".into()))
}
