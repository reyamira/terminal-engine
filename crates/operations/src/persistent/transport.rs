use super::{dispatch::Host, framing::response_frame};
use crate::local_socket;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct RequestFrame {
    frame: Vec<u8>,
    _bytes: OwnedSemaphorePermit,
}

pub(super) async fn read_requests(
    mut reader: impl AsyncBufRead + Unpin,
    sender: mpsc::Sender<RequestFrame>,
    budget: Arc<Semaphore>,
    disconnected: CancellationToken,
    request_timeout: Duration,
) {
    loop {
        // Keep idle clients connected; start the deadline only after the first byte.
        let ready = tokio::select! {
            _ = disconnected.cancelled() => break,
            available = reader.fill_buf() => matches!(available, Ok(bytes) if !bytes.is_empty()),
        };
        if !ready {
            break;
        }
        let frame = tokio::select! {
            _ = disconnected.cancelled() => break,
            frame = timeout(request_timeout, local_socket::read_frame(&mut reader)) => match frame {
                Ok(Ok(Some(frame))) => frame,
                _ => break,
            },
        };
        // Never wait for queue space: keep reading through to EOF behind pending work.
        let Ok(bytes) = budget.clone().try_acquire_many_owned(frame.len() as u32) else {
            break;
        };
        if sender
            .try_send(RequestFrame {
                frame,
                _bytes: bytes,
            })
            .is_err()
        {
            break;
        }
    }
    disconnected.cancel();
}

pub(super) async fn write_reply(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
    cancellation: &CancellationToken,
    shutdown: &CancellationToken,
    reply_timeout: Duration,
    on_disconnect: impl Future<Output = ()>,
) -> bool {
    let write = timeout(reply_timeout, writer.write_all(frame));
    tokio::pin!(write);
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => return false,
        _ = cancellation.cancelled() => {
            // A peer may stop requests but still read its cancellation receipt.
            // Revoke ownership now, without waiting for its receive buffer.
            on_disconnect.await;
        }
        result = &mut write => return matches!(result, Ok(Ok(()))),
    }
    // Resume the same write future: restarting write_all could duplicate a prefix.
    tokio::select! {
        _ = shutdown.cancelled() => false,
        result = write => matches!(result, Ok(Ok(()))),
    }
}

pub(super) async fn connection(
    host: Arc<Host>,
    stream: UnixStream,
    shutdown: CancellationToken,
    budget: Arc<Semaphore>,
    slot: OwnedSemaphorePermit,
) {
    let cancellation = shutdown.child_token();
    let (reader, mut writer) = stream.into_split();
    let (sender, mut receiver) = mpsc::channel(16);
    let reader = tokio::spawn(read_requests(
        BufReader::new(reader),
        sender,
        budget,
        cancellation.clone(),
        REQUEST_TIMEOUT,
    ));
    let mut attached = None;
    loop {
        let RequestFrame { frame, _bytes } = tokio::select! {
            biased;
            _ = cancellation.cancelled() => break,
            frame = receiver.recv() => match frame { Some(frame) => frame, None => break },
        };
        let result = host
            .dispatch(&mut attached, frame, cancellation.clone())
            .await;
        drop(_bytes);
        let frame = response_frame(result);
        if !write_reply(
            &mut writer,
            &frame,
            &cancellation,
            &shutdown,
            REPLY_TIMEOUT,
            host.disconnect(&mut attached),
        )
        .await
        {
            break;
        }
    }
    cancellation.cancel();
    reader.abort();
    let _ = reader.await;
    host.disconnect(&mut attached).await;
    drop(receiver);
    // Return admission before closing the reply side, so EOF permits reconnection.
    drop(slot);
}
