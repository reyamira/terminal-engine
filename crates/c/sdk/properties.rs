//! Bounded codec properties without PTYs, executables, files, or networking.
use super::{
    Listener, api,
    wire::{Decode, Decoder, Encode, Encoder},
};
use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
};

#[derive(Clone, Copy)]
enum Shape<'a> {
    Number(usize),
    Bool,
    Tag(usize),
    Record(&'a [Shape<'a>]),
    String,
    Option(&'a Shape<'a>),
    Vector(&'a Shape<'a>),
    Map,
}

struct Reference<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reference<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let bytes = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(bytes)
    }

    fn count(&mut self) -> Option<usize> {
        let b = self.take(4)?;
        Some(
            (b[0] as usize)
                | ((b[1] as usize) << 8)
                | ((b[2] as usize) << 16)
                | ((b[3] as usize) << 24),
        )
    }

    fn string(&mut self) -> Option<&'a str> {
        let len = self.count()?;
        std::str::from_utf8(self.take(len)?).ok()
    }

    fn walk(&mut self, shape: Shape<'_>) -> Option<()> {
        match shape {
            Shape::Number(width) => {
                self.take(width)?;
            }
            Shape::Bool => {
                if self.take(1)?[0] > 1 {
                    return None;
                }
            }
            Shape::Tag(variants) => {
                if self.count()? >= variants {
                    return None;
                }
            }
            Shape::Record(fields) => {
                for field in fields {
                    self.walk(*field)?;
                }
            }
            Shape::String => {
                self.string()?;
            }
            Shape::Option(inner) => match self.take(1)?[0] {
                0 => (),
                1 => self.walk(*inner)?,
                _ => return None,
            },
            Shape::Vector(inner) => {
                let count = self.count()?;
                // Every element shape used here consumes at least one byte.
                if count > self.bytes.len() - self.at {
                    return None;
                }
                for _ in 0..count {
                    self.walk(*inner)?;
                }
            }
            Shape::Map => {
                let count = self.count()?;
                if count > (self.bytes.len() - self.at) / 8 {
                    return None;
                }
                let mut keys = HashSet::new();
                for _ in 0..count {
                    let key = self.string()?;
                    self.string()?;
                    if !keys.insert(key) {
                        return None;
                    }
                }
            }
        }
        Some(())
    }
}

fn compare_decode<T: Decode>(bytes: &[u8], shape: Shape<'_>) -> Option<T> {
    let mut reference = Reference { bytes, at: 0 };
    let expected = reference.walk(shape).is_some();
    let mut input = Decoder(bytes);
    let actual = T::decode(&mut input);
    assert_eq!(actual.is_ok(), expected, "bytes={bytes:?}");
    if let Ok(value) = actual {
        assert_eq!(input.0.len(), bytes.len() - reference.at);
        assert_eq!(input.finish().is_ok(), reference.at == bytes.len());
        Some(value)
    } else {
        None
    }
}

fn compare<T: Decode + Encode + PartialEq + Debug>(bytes: &[u8], shape: Shape<'_>) {
    if let Some(value) = compare_decode::<T>(bytes, shape) {
        let mut encoded = Encoder::default();
        value.encode(&mut encoded).unwrap();
        let mut replay = Decoder(&encoded.bytes);
        assert_eq!(T::decode(&mut replay).unwrap(), value);
        replay.finish().unwrap();
    }
}

fn properties(bytes: &[u8]) {
    compare::<u64>(bytes, Shape::Number(8));
    compare::<bool>(bytes, Shape::Bool);
    compare::<String>(bytes, Shape::String);
    compare::<Option<u64>>(bytes, Shape::Option(&Shape::Number(8)));
    compare::<Vec<u8>>(bytes, Shape::Vector(&Shape::Number(1)));
    compare::<Vec<String>>(bytes, Shape::Vector(&Shape::String));
    compare::<Vec<Vec<u8>>>(bytes, Shape::Vector(&Shape::Vector(&Shape::Number(1))));
    compare::<HashMap<String, String>>(bytes, Shape::Map);
    let _ = compare_decode::<api::KeyAction>(bytes, Shape::Tag(3));
    let _ = compare_decode::<api::ScrollEvent>(
        bytes,
        Shape::Record(&[
            Shape::Number(4),
            Shape::Number(4),
            Shape::Number(4),
            Shape::Number(4),
            Shape::Bool,
        ]),
    );
    let _ = compare_decode::<api::PointerInput>(
        bytes,
        Shape::Record(&[
            Shape::Tag(3),
            Shape::Tag(5),
            Shape::Number(4),
            Shape::Number(4),
            Shape::Number(8),
            Shape::Number(8),
            Shape::Number(4),
            Shape::Number(1),
            Shape::Bool,
        ]),
    );
}

fn next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state ^ (*state >> 29)
}

#[test]
fn decoder_matches_bounded_wire_reference() {
    // Independent wire fixtures include valid nesting, duplicate keys, invalid
    // UTF-8, invalid option/bool tags, huge lengths, and trailing arguments.
    let seeds: &[&[u8]] = &[
        &[],
        &[0],
        &[1],
        &[2],
        &[255],
        &[0; 8],
        &[255; 8],
        &[0; 17],
        &[0; 38],
        &[1, 1, 2, 3, 4, 5, 6, 7, 8],
        &[0, 0, 0, 0],
        &[255, 255, 255, 255],
        &[3, 0, 0, 0, b'a', 0, b'b'],
        &[2, 0, 0, 0, 0xc2, 0xa3],
        &[1, 0, 0, 0, 0xff],
        &[2, 0, 0, 0, 1, 0, 0, 0, b'a', 0, 0, 0, 0],
        &[2, 0, 0, 0, 1, 0, 0, 0, b'a', 1, 0, 0, 0, b'b'],
        &[1, 0, 0, 0, 1, 0, 0, 0, b'k', 1, 0, 0, 0, b'v'],
        &[
            2, 0, 0, 0, 1, 0, 0, 0, b'k', 0, 0, 0, 0, 1, 0, 0, 0, b'k', 0, 0, 0, 0,
        ],
    ];
    for seed in seeds {
        for end in 0..=seed.len() {
            properties(&seed[..end]);
        }
    }
    let mut state = 0x5445_4445_434f_4445;
    let mut bytes = [0_u8; 128];
    for round in 0..4096 {
        let len = if round % 2 == 0 {
            let seed = seeds[next(&mut state) as usize % seeds.len()];
            bytes[..seed.len()].copy_from_slice(seed);
            if !seed.is_empty() {
                let at = next(&mut state) as usize % seed.len();
                bytes[at] ^= 1 << (next(&mut state) % 8);
            }
            seed.len()
        } else {
            let len = next(&mut state) as usize % (bytes.len() + 1);
            for byte in &mut bytes[..len] {
                *byte = (next(&mut state) >> 32) as u8;
            }
            len
        };
        properties(&bytes[..len]);
    }
}

#[test]
fn floating_point_wire_preserves_all_bits() {
    let mut state = 0x464c_4f41_5442_4954;
    for bits in [0, u64::MAX, 0x7ff0_0000_0000_0000, 0x8000_0000_0000_0000]
        .into_iter()
        .chain((0..1024).map(|_| next(&mut state)))
    {
        let bytes = bits.to_le_bytes();
        let mut input = Decoder(&bytes);
        let value = f64::decode(&mut input).unwrap();
        assert_eq!(value.to_bits(), bits);
        input.finish().unwrap();
        let mut out = Encoder::default();
        value.encode(&mut out).unwrap();
        assert_eq!(out.bytes, bytes);
    }
}

#[derive(Default)]
struct Events {
    values: Vec<(u64, Vec<u8>)>,
    final_calls: usize,
}

extern "C" fn collect(context: u64, sequence: u64, data: *const u8, len: usize) {
    // The test owns this context until the listener's final synchronous call.
    let events = unsafe { &mut *(context as *mut Events) };
    if data.is_null() {
        events.final_calls += 1;
        events.values.push((sequence, Vec::new()));
    } else {
        events.values.push((
            sequence,
            unsafe { std::slice::from_raw_parts(data, len) }.to_vec(),
        ));
    }
}

#[test]
fn listener_borrows_events_then_releases_context_once() {
    let mut events = Events::default();
    let listener = Listener {
        context: (&mut events as *mut Events) as u64,
        callback: collect,
    };
    let bytes = vec![0, 0xff, b'a', 0xc2, 0xa3];
    api::EventListener::on_event(
        &listener,
        17,
        api::Event::Output {
            bytes: bytes.clone(),
        },
    );
    api::EventListener::on_event(
        &listener,
        18,
        api::Event::Resize {
            columns: 80,
            rows: 24,
        },
    );
    api::EventListener::on_event(&listener, 19, api::Event::Exit { code: -7 });
    api::EventListener::on_event(&listener, 20, api::Event::Drained);
    assert_eq!(events.final_calls, 0);
    let mut output = vec![0, 0, 0, 0, 5, 0, 0, 0];
    output.extend_from_slice(&bytes);
    assert_eq!(
        events.values,
        vec![
            (17, output),
            (18, vec![1, 0, 0, 0, 80, 0, 0, 0, 24, 0, 0, 0]),
            (19, vec![2, 0, 0, 0, 249, 255, 255, 255]),
            (20, vec![3, 0, 0, 0]),
        ]
    );
    drop(listener);
    assert_eq!(events.final_calls, 1);
    assert_eq!(events.values.last(), Some(&(0, Vec::new())));
}
