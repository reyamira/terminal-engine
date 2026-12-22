//! Only IDs, never process pointers, travel inside SDK messages.
use super::wire::{Decode, Decoder, Encode, Encoder, WireResult};
use std::{
    any::Any,
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

type Object = Arc<dyn Any + Send + Sync>;
static OBJECTS: LazyLock<Mutex<HashMap<u64, Object>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

// Publish all owned handles together, only after encoding the whole result.
#[derive(Default)]
pub(super) struct PendingHandles(Vec<(u64, Object)>);

impl PendingHandles {
    pub fn publish(self) -> WireResult<()> {
        if !self.0.is_empty() {
            let mut objects = OBJECTS.lock().unwrap();
            // Reserve first so a failure cannot publish only some returned handles.
            objects
                .try_reserve(self.0.len())
                .map_err(|error| error.to_string())?;
            objects.extend(self.0);
        }
        Ok(())
    }
}

impl<T: Any + Send + Sync> Encode for Arc<T> {
    fn encode(&self, out: &mut Encoder) -> WireResult<()> {
        let id = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| "SDK handle space exhausted")?;
        out.handles.0.push((id, self.clone()));
        id.encode(out)
    }
}

impl<T: Any + Send + Sync> Decode for Arc<T> {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
        let id = u64::decode(input)?;
        let object = OBJECTS.lock().unwrap().get(&id).cloned();
        object
            .ok_or("unknown or released handle")?
            .downcast::<T>()
            .map_err(|_| "incorrect handle type".into())
    }
}

pub(super) fn release(id: u64) -> bool {
    // Destruction can join an owner that is making a foreign callback.
    let removed = OBJECTS.lock().unwrap().remove(&id);
    removed.is_some()
}
