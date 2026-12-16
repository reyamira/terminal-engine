use super::Session;
use crate::{
    Result,
    stream::{Options, Sink},
};

impl Session {
    /// Observe future activity only. Installing a sink opts into raw output,
    /// including any echoed secrets. Call `stop_stream` to check flush errors.
    pub fn start_stream(&mut self, options: Options, sink: impl Sink + 'static) -> Result<()> {
        self.effects.borrow_mut().stream.start(options, sink)?;
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            pty.take_delivery(options.delivery);
        }
        Ok(())
    }

    /// Observe future output and lifecycle events without replacing the primary sink.
    /// This exposes raw output, including echoed secrets, but never input or replies.
    /// Drop the subscription to stop. Existing stream and recording ownership stays unchanged.
    pub fn observe_output(
        &mut self,
        sink: impl FnMut(crate::stream::Event<'_>) + 'static,
    ) -> crate::stream::Subscription {
        self.effects.borrow_mut().stream.observe(sink)
    }

    /// Report completed writes, not queued bytes, for an attached transport.
    pub fn report_attached_delivery(&mut self, bytes: u64) -> Result<()> {
        if !matches!(&*self.outbound, super::Outbound::Attached { .. }) {
            return Err("only an attached host can report delivery".into());
        }
        self.outbound.live()?;
        self.effects.borrow_mut().stream.delivered(bytes);
        self.check_reply()
    }

    /// Detach the sink and flush it without closing this session.
    pub fn stop_stream(&mut self) -> Result<()> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            self.effects
                .borrow_mut()
                .stream
                .delivered(pty.take_delivery(false));
        }
        self.effects.borrow_mut().stream.stop()
    }

    pub fn is_streaming(&self) -> bool {
        self.effects.borrow().stream.primary_active()
    }
}
