//! Frozen remote schemas from terminal-engine-remote 0.8.0 on crates.io.
//!
//! Archive: https://static.crates.io/crates/terminal-engine-remote/terminal-engine-remote-0.8.0.crate
//! SHA-256: 8297f8cbd608f8d70c10d2c956e636f9996dbf386b3ea17569534e7eedc33282
//! Source revision: 2733b4092b4fed1fe189b74399dc399f406754ff.
//! `protocol.rs` is the published file, minus its internal test-module declaration.
//! Nested engine, artifact and collaboration payload types still use this checkout;
//! these fixtures establish remote envelope compatibility, not native snapshot portability.

#![allow(dead_code)]

pub mod protocol;

// Published src/network.rs constants and Opening, with paths bound to the frozen schema.
pub const ALPN: &[u8] = b"terminal-engine/remote/2";
pub const NEGOTIATION_ALPN: &[u8] = b"terminal-engine/remote/2/capabilities/1";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Opening {
    Negotiate { negotiate: protocol::Negotiation },
    Replace { predecessor: [u8; 32] },
    Command(protocol::Request),
}

// Independently implement the released four-byte, big-endian JSON framing.
// Do not use the candidate's network codec or candidate request/response readers.
pub async fn send(send: &mut iroh::endpoint::SendStream, value: &impl serde::Serialize) {
    let bytes = serde_json::to_vec(value).unwrap();
    send.write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .unwrap();
    send.write_all(&bytes).await.unwrap();
}

pub async fn receive<T: serde::de::DeserializeOwned>(
    receive: &mut iroh::endpoint::RecvStream,
) -> crate::Result<T> {
    let mut size = [0; 4];
    receive
        .read_exact(&mut size)
        .await
        .map_err(|error| crate::Error::Disconnected(error.to_string()))?;
    let size = u32::from_be_bytes(size) as usize;
    if size > protocol::MAX_FRAME {
        return Err(crate::Error::Invalid("released frame exceeds limit".into()));
    }
    let mut bytes = vec![0; size];
    receive
        .read_exact(&mut bytes)
        .await
        .map_err(|error| crate::Error::Disconnected(error.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|error| crate::Error::Invalid(error.to_string()))
}
