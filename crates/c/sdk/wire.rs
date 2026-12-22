//! Positional encoding specified by terminal-engine-interop.h and schema.json.
use std::{collections::HashMap, mem, str};

use super::handles::PendingHandles;

pub(super) type WireResult<T> = Result<T, String>;

#[derive(Default)]
pub(super) struct Encoder {
    pub bytes: Vec<u8>,
    pub handles: PendingHandles,
}

impl Encoder {
    fn length(&mut self, len: usize) -> WireResult<()> {
        u32::try_from(len)
            .map_err(|_| "value exceeds SDK length limit")?
            .encode(self)
    }
}

pub(super) struct Decoder<'a>(pub &'a [u8]);

impl<'a> Decoder<'a> {
    fn take(&mut self, len: usize) -> WireResult<&'a [u8]> {
        let (value, rest) = self.0.split_at_checked(len).ok_or("truncated argument")?;
        self.0 = rest;
        Ok(value)
    }

    pub fn finish(&self) -> WireResult<()> {
        if !self.0.is_empty() {
            return Err("trailing arguments".into());
        }
        Ok(())
    }
}

pub(super) trait Encode: Sized {
    fn encode(&self, out: &mut Encoder) -> WireResult<()>;

    fn encode_items(items: &[Self], out: &mut Encoder) -> WireResult<()> {
        items.iter().try_for_each(|item| item.encode(out))
    }
}

pub(super) trait Decode: Sized {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self>;

    fn decode_items(len: usize, input: &mut Decoder<'_>) -> WireResult<Vec<Self>> {
        // Never reserve from an untrusted count. A truncated element fails immediately.
        let mut items = Vec::new();
        for _ in 0..len {
            items.push(Self::decode(input)?);
        }
        Ok(items)
    }
}

macro_rules! number {
    ($t:ty) => {
        impl Encode for $t {
            fn encode(&self, out: &mut Encoder) -> WireResult<()> {
                out.bytes.extend_from_slice(&self.to_le_bytes());
                Ok(())
            }
        }
        impl Decode for $t {
            fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
                let bytes = input.take(mem::size_of::<Self>())?;
                Ok(Self::from_le_bytes(bytes.try_into().unwrap()))
            }
        }
    };
}
number!(u16);
number!(u32);
number!(i32);
number!(i8);
number!(i16);
number!(u64);
number!(i64);
number!(f32);
number!(f64);

impl Encode for () {
    fn encode(&self, _: &mut Encoder) -> WireResult<()> {
        Ok(())
    }
}

impl Decode for () {
    fn decode(_: &mut Decoder<'_>) -> WireResult<Self> {
        Ok(())
    }
}

impl Encode for u8 {
    fn encode(&self, out: &mut Encoder) -> WireResult<()> {
        out.bytes.push(*self);
        Ok(())
    }

    fn encode_items(items: &[Self], out: &mut Encoder) -> WireResult<()> {
        out.bytes.extend_from_slice(items);
        Ok(())
    }
}

impl Decode for u8 {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
        Ok(input.take(1)?[0])
    }

    fn decode_items(len: usize, input: &mut Decoder<'_>) -> WireResult<Vec<Self>> {
        Ok(input.take(len)?.to_vec())
    }
}

impl Encode for bool {
    fn encode(&self, out: &mut Encoder) -> WireResult<()> {
        u8::from(*self).encode(out)
    }
}

impl Decode for bool {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
        match u8::decode(input)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("expected a zero or one tag".into()),
        }
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, out: &mut Encoder) -> WireResult<()> {
        self.is_some().encode(out)?;
        if let Some(value) = self {
            value.encode(out)?;
        }
        Ok(())
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
        bool::decode(input)?.then(|| T::decode(input)).transpose()
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, out: &mut Encoder) -> WireResult<()> {
        out.length(self.len())?;
        T::encode_items(self, out)
    }
}

impl<T: Decode> Decode for Vec<T> {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
        T::decode_items(u32::decode(input)? as usize, input)
    }
}

impl Encode for String {
    fn encode(&self, out: &mut Encoder) -> WireResult<()> {
        out.length(self.len())?;
        u8::encode_items(self.as_bytes(), out)
    }
}

impl Decode for String {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
        let len = u32::decode(input)? as usize;
        str::from_utf8(input.take(len)?)
            .map(str::to_owned)
            .map_err(|e| e.to_string())
    }
}

impl Encode for HashMap<String, String> {
    fn encode(&self, out: &mut Encoder) -> WireResult<()> {
        out.length(self.len())?;
        for (key, value) in self {
            key.encode(out)?;
            value.encode(out)?;
        }
        Ok(())
    }
}

impl Decode for HashMap<String, String> {
    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {
        let mut values = HashMap::new();
        for _ in 0..u32::decode(input)? {
            let key = String::decode(input)?;
            if values.insert(key, String::decode(input)?).is_some() {
                return Err("duplicate map key".into());
            }
        }
        Ok(values)
    }
}
