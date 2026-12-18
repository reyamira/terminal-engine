use super::{HostOwner, HostedSessions, InputRecord, invalid};
use crate::{Access, EndpointId, Error, MAX_INPUT, Request, Response, Result, SessionId, Uuid};

impl<S: HostedSessions> HostOwner<S> {
    pub(super) fn input_fingerprint(&self, request: &Request) -> Result<(Uuid, blake3::Hash)> {
        let mut fingerprint = blake3::Hasher::new_keyed(&self.fingerprint_key);
        let id = match request {
            Request::Input { id, bytes } => {
                if bytes.len() > MAX_INPUT {
                    return Err(invalid("input exceeds MAX_INPUT"));
                }
                fingerprint.update(b"terminal-engine remote literal input v1\0");
                fingerprint.update(bytes);
                *id
            }
            Request::Key { id, event } => {
                if event.text.len() > MAX_INPUT {
                    return Err(invalid("key text exceeds MAX_INPUT"));
                }
                // Hash intent before encoding: retries must not depend on new modes.
                fingerprint.update(b"terminal-engine remote typed input v1\0");
                serde_json::to_writer(&mut fingerprint, event)
                    .expect("key event serialization into a hasher cannot fail");
                *id
            }
            Request::Paste {
                id,
                bytes,
                approved,
                bracketed,
            } => {
                if !approved {
                    return Err(invalid("paste requires explicit approval"));
                }
                if bytes.len() > MAX_INPUT {
                    return Err(invalid("paste exceeds MAX_INPUT"));
                }
                fingerprint.update(b"terminal-engine remote approved paste v1\0");
                fingerprint.update(&[u8::from(*approved), u8::from(*bracketed)]);
                fingerprint.update(bytes);
                *id
            }
            Request::Mouse { id, event } => {
                if event.action.len() > 16 || event.button.len() > 16 {
                    return Err(invalid("mouse action or button exceeds limit"));
                }
                fingerprint.update(b"terminal-engine remote mouse input v1\0");
                serde_json::to_writer(&mut fingerprint, event)
                    .map_err(|error| Error::Invalid(error.to_string()))?;
                *id
            }
            Request::Focus { id, focused } => {
                fingerprint.update(b"terminal-engine remote focus input v1\0");
                fingerprint.update(&[u8::from(*focused)]);
                *id
            }
            _ => unreachable!("input request required"),
        };
        fingerprint.update(id.as_bytes());
        Ok((id, fingerprint.finalize()))
    }

    pub(super) fn submit_input(
        &mut self,
        connection: Uuid,
        peer: EndpointId,
        access: Access,
        session: SessionId,
        request: &mut Request,
    ) -> Result<Response> {
        if !access.write {
            return Err(Error::Denied);
        }
        let (id, fingerprint) = self.input_fingerprint(request)?;
        let key = (peer, session, id);
        if let Some(record) = self.ledger.peek(&key) {
            if record.fingerprint != fingerprint {
                return Err(invalid("input identifier already names different input"));
            }
            return Ok(Response::Input(self.input_status(session, record)?));
        }
        self.writer(connection, access)?;
        self.make_input_room()?;
        let result = self
            .scheduler
            .with_session(session, |session| match request {
                Request::Input { bytes, .. } => session.send_with_receipt(bytes).map(Some),
                Request::Key { event, .. } => {
                    let input = crate::KeyInput {
                        text: std::mem::take(&mut event.text),
                        ..*event
                    };
                    session.keyboard_with_receipt(input, MAX_INPUT)
                }
                Request::Paste {
                    bytes, bracketed, ..
                } => session.paste_with_receipt(bytes, *bracketed, MAX_INPUT),
                Request::Mouse { event, .. } => {
                    let input = crate::MouseInput {
                        action: std::mem::take(&mut event.action),
                        button: std::mem::take(&mut event.button),
                        ..*event
                    };
                    session.mouse_with_receipt(input, MAX_INPUT)
                }
                Request::Focus { focused, .. } => session.focus_with_receipt(*focused, MAX_INPUT),
                _ => unreachable!("input request required"),
            })
            .expect("attached session exists")
            .1;
        let result = match result {
            Ok(Some(receipt)) => Ok(receipt),
            Ok(None) => return Err(invalid("encoded input exceeds MAX_INPUT")),
            Err(error) => Err(error),
        };
        let record = InputRecord {
            fingerprint,
            result,
            #[cfg(feature = "delivery-store")]
            durable: None,
        };
        let status = self.input_status(session, &record);
        self.ledger.put(key, record);
        Ok(Response::Input(status?))
    }

    pub(super) fn make_input_room(&mut self) -> Result<()> {
        if self.ledger.len() < self.ledger.cap().get() {
            return Ok(());
        }
        // Pending durable receipts must survive until their final update is queued.
        // Admission, not the publisher pump, pays for finding an evictable entry.
        let candidate = self.ledger.iter().rev().find_map(|(key, _)| {
            #[cfg(feature = "delivery-store")]
            if self
                .delivery
                .as_ref()
                .is_some_and(|delivery| delivery.pending.contains_key(key))
            {
                return None;
            }
            Some(*key)
        });
        match candidate {
            Some(key) => {
                self.ledger.pop(&key);
                Ok(())
            }
            None => Err(Error::Busy),
        }
    }
}
