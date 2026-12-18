//! Typed input. Encoding belongs to the live host terminal.

use terminal_engine::MouseInput;
pub use terminal_engine::{KeyAction, KeyInput, PhysicalKey};

use crate::{Client, Error, InputStatus, Request, Response, Result, Uuid};

impl Client {
    /// Encode and submit once with the host terminal's current input modes.
    /// Use a fresh ID for each intentional key. After uncertainty, query `Request::Receipt`.
    /// This requires an attachment and its writer lease; it never claims or replays input.
    pub async fn key(&self, id: Uuid, event: KeyInput) -> Result<InputStatus> {
        key_status(self.call(Request::Key { id, event }).await?)
    }

    /// Submit a paste explicitly approved for the reviewed bracketed-paste mode.
    /// Mode changes reject the paste. Never retry uncertain input; query its receipt.
    pub async fn paste(&self, id: Uuid, bytes: Vec<u8>, bracketed: bool) -> Result<InputStatus> {
        key_status(
            self.call(Request::Paste {
                id,
                bytes,
                approved: true,
                bracketed,
            })
            .await?,
        )
    }

    /// Submit one pointer intent under the current attachment's writer lease.
    pub async fn mouse(&self, id: Uuid, event: MouseInput) -> Result<InputStatus> {
        key_status(self.call(Request::Mouse { id, event }).await?)
    }

    /// Submit one focus intent under the current attachment's writer lease.
    pub async fn focus(&self, id: Uuid, focused: bool) -> Result<InputStatus> {
        key_status(self.call(Request::Focus { id, focused }).await?)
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

    /// Submit a paste explicitly approved for the reviewed bracketed-paste mode.
    pub async fn paste(
        &self,
        host: crate::EndpointId,
        session: crate::SessionId,
        id: Uuid,
        bytes: Vec<u8>,
        bracketed: bool,
    ) -> Result<InputStatus> {
        key_status(
            self.remote(
                host,
                Some(session),
                Request::Paste {
                    id,
                    bytes,
                    approved: true,
                    bracketed,
                },
            )
            .await?,
        )
    }

    /// Submit one pointer intent under this application's grant and writer lease.
    pub async fn mouse(
        &self,
        host: crate::EndpointId,
        session: crate::SessionId,
        id: Uuid,
        event: MouseInput,
    ) -> Result<InputStatus> {
        key_status(
            self.remote(host, Some(session), Request::Mouse { id, event })
                .await?,
        )
    }

    /// Submit one focus intent under this application's grant and writer lease.
    pub async fn focus(
        &self,
        host: crate::EndpointId,
        session: crate::SessionId,
        id: Uuid,
        focused: bool,
    ) -> Result<InputStatus> {
        key_status(
            self.remote(host, Some(session), Request::Focus { id, focused })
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
    Err(Error::Invalid("unexpected typed input response".into()))
}
