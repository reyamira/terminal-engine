#![no_main]
use libfuzzer_sys::fuzz_target;
use terminal_engine::Session;
use terminal_engine_fuzz::{MAX_INPUT, options, visible};

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    let mut whole = Session::replay(options()).unwrap();
    let mut split = Session::replay(options()).unwrap();
    whole.feed(data).unwrap();
    let chunk = usize::from(data.first().copied().unwrap_or(0) % 31) + 1;
    for bytes in data.chunks(chunk) {
        split.feed(bytes).unwrap();
    }
    assert_eq!(visible(&mut whole), visible(&mut split));
    // A rejected geometry must not alter the previous terminal geometry.
    let before = visible(&mut split);
    assert!(split.resize(0, 8, 8, 16).is_err());
    assert_eq!(before, visible(&mut split));
    let columns = 16 + u32::from(data.first().copied().unwrap_or(0) % 32);
    for session in [&mut whole, &mut split] {
        session.resize(columns, 8, 8, 16).unwrap();
    }
    assert_eq!(visible(&mut whole), visible(&mut split));
});
