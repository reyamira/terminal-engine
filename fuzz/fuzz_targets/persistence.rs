#![no_main]
use libfuzzer_sys::fuzz_target;
use terminal_engine::{
    Session,
    persistence::{Checkpoint, Compression, Limits, Metadata, Options, RecoveredSnapshot, recover},
};
use terminal_engine_fuzz::{MAX_INPUT, options};

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    let limits = Limits {
        max_envelope_bytes: 64 * 1024,
        max_metadata_bytes: 4096,
        max_snapshot_bytes: MAX_INPUT,
        max_chain_depth: 3,
        max_recovery_candidates: 4,
        max_recovery_bytes: 4 * MAX_INPUT as u64,
    };
    if let Ok(decoded) = RecoveredSnapshot::decode(data, None, &limits) {
        assert!(decoded.native_snapshot().len() <= limits.max_snapshot_bytes);
        assert!(decoded.descriptor().depth <= limits.max_chain_depth);
        // Deliberately never restore arbitrary native bytes.
    }
    let session = Session::replay(options()).unwrap();
    let first_metadata = Metadata::capture(&session, 1);
    let second_metadata = Metadata::capture(&session, 2);
    let options = Options {
        compression: if data.first().copied().unwrap_or(0) & 1 == 0 {
            Compression::None
        } else {
            Compression::Zlib
        },
        max_incremental_depth: 3,
        limits,
    };
    if data.is_empty() {
        assert!(Checkpoint::encode(data, first_metadata, None, &options).is_err());
        return;
    }
    let first = Checkpoint::encode(data, first_metadata, None, &options).unwrap();
    let base = RecoveredSnapshot::decode(first.as_bytes(), None, &options.limits).unwrap();
    let mut too_small = options.limits.clone();
    too_small.max_envelope_bytes = first.as_bytes().len() - 1;
    assert!(RecoveredSnapshot::decode(first.as_bytes(), None, &too_small).is_err());
    assert_eq!(base.native_snapshot(), data);
    let mut changed = data.to_vec();
    if let Some(byte) = changed.last_mut() {
        *byte ^= 1;
    }
    let second = Checkpoint::encode(&changed, second_metadata, Some(&base), &options).unwrap();
    let recovered =
        RecoveredSnapshot::decode(second.as_bytes(), Some(&base), &options.limits).unwrap();
    assert_eq!(recovered.native_snapshot(), changed);
    let mut corrupt = second.as_bytes().to_vec();
    let index = usize::from(data.first().copied().unwrap_or(0)) % corrupt.len();
    corrupt[index] ^= 1;
    assert!(RecoveredSnapshot::decode(&corrupt, Some(&base), &options.limits).is_err());
    let recovery = recover(
        [first.as_bytes(), corrupt.as_slice(), second.as_bytes()],
        &options.limits,
    );
    assert_eq!(recovery.snapshot.unwrap().native_snapshot(), changed);
});
