use super::{Client, deadline};
use crate::{Error, Response, Result, images, network};

impl Client {
    pub(crate) async fn images(
        &self,
        plan: images::Plan,
        cache: &mut images::Cache,
    ) -> Result<Vec<images::Record>> {
        Ok(self.fetch_images(plan, cache).await?.records)
    }

    /// Fetch only missing resources on an independent binary QUIC stream.
    /// Brokers can forward these verified blobs without decoding image pixels.
    #[cfg(feature = "device")]
    pub(crate) async fn image_batch(&self, plan: images::Plan) -> Result<images::Batch> {
        let mut state = self.inner.image_cache.lock().await;
        if state.0 != Some(plan.next.session) {
            *state = (Some(plan.next.session), images::Cache::default());
        }
        self.fetch_images(plan, &mut state.1).await
    }

    async fn fetch_images(
        &self,
        mut plan: images::Plan,
        cache: &mut images::Cache,
    ) -> Result<images::Batch> {
        plan.validate()?;
        let downstream_known = std::mem::replace(&mut plan.known, cache.ids());
        self.negotiated_protocol()
            .await?
            .require(images::OPERATION)?;
        let _permit = self
            .inner
            .image_requests
            .try_acquire()
            .map_err(|_| Error::Busy)?;
        let connection = {
            let state = self.lock().await?;
            if state
                .attachment
                .as_ref()
                .and_then(crate::Request::attachment)
                != Some(plan.next.session)
            {
                return Err(Error::Invalid("image request attachment mismatch".into()));
            }
            state
                .live
                .as_ref()
                .ok_or_else(super::disconnected)?
                .connection
                .clone()
        };
        let mut batch = self
            .until_closed(deadline(
                async {
                    let mut wire = network::open(&connection).await?;
                    network::send(
                        &mut wire,
                        &images::Opening::Images {
                            session_images: plan,
                        },
                    )
                    .await?;
                    match super::commands::response_result(
                        network::receive::<Response>(&mut wire).await?,
                    )? {
                        Response::Ok => images::receive_batch(&mut wire, cache).await,
                        _ => Err(Error::Invalid(
                            "expected image stream acknowledgement".into(),
                        )),
                    }
                },
                self.inner.config.request_timeout,
            ))
            .await?;
        cache.complete(&mut batch, &downstream_known)?;
        cache.insert_batch(&batch)?;
        Ok(batch)
    }
}
