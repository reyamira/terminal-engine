//! A version-2 peer that deliberately drops individual acknowledgements.
//! Advertise only the protocol this peer implements, not capability negotiation.
use iroh::{
    Endpoint,
    endpoint::{Connection, RecvStream, SendStream},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use terminal_engine_remote::{Network, Request, Response, TERMINAL_ALPN};

pub async fn bind(network: Network) -> Endpoint {
    let endpoint = network.bind().await.unwrap();
    endpoint.set_alpns(vec![TERMINAL_ALPN.to_vec()]);
    endpoint
}

pub async fn receive<T: DeserializeOwned>(recv: &mut RecvStream) -> T {
    let mut size = [0; 4];
    recv.read_exact(&mut size).await.unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(size) as usize];
    recv.read_exact(&mut bytes).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub async fn send(send: &mut SendStream, value: &impl Serialize) {
    let bytes = serde_json::to_vec(value).unwrap();
    send.write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .unwrap();
    send.write_all(&bytes).await.unwrap();
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Opening {
    Replace {
        #[serde(rename = "predecessor")]
        _predecessor: [u8; 32],
    },
    Command(Request),
}

pub async fn accept(endpoint: &Endpoint) -> (Connection, SendStream, RecvStream) {
    let connection = endpoint.accept().await.unwrap().await.unwrap();
    let (mut send_stream, mut recv) = connection.accept_bi().await.unwrap();
    assert!(matches!(
        receive::<Opening>(&mut recv).await,
        Opening::Command(Request::List) | Opening::Replace { .. }
    ));
    send(&mut send_stream, &Response::Sessions(Vec::new())).await;
    (connection, send_stream, recv)
}
