use super::*;
use crate::Terminal;
use std::num::NonZeroU16;

/// Upstream may add resize request kinds without an ABI break, and asks
/// callbacks to ignore tags they don't handle. The trampoline must skip
/// the closure for such a tag rather than abort (e.g. by `expect`ing the
/// conversion inside `extern "C"`), while still delivering known tags.
#[test]
fn resize_window_skips_unknown_tags() {
    let seen = std::cell::RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 2).unwrap();
    terminal
        .on_resize_window(|_, request| seen.borrow_mut().push(request))
        .unwrap();
    // `GRID + 1`, then `GRID` as the positive control.
    terminal.vt_write(b"resize:unknown");
    terminal.vt_write(b"resize:grid");
    drop(terminal);
    assert_eq!(
        seen.into_inner(),
        [ResizeWindow::Grid {
            rows: NonZeroU16::new(30),
            columns: NonZeroU16::new(100),
        }]
    );
}

/// Upstream may add unknown-sequence kinds and OSC terminators without an
/// ABI break, and fills the union with `lib.TaggedUnion.cval`, which
/// leaves bytes outside the active field (the whole union, for a kind
/// without a payload) undefined. The trampoline must read only the tag
/// and then the field it names, and skip the closure for a kind or
/// terminator it doesn't know, while still delivering known ones.
#[test]
fn unknown_sequence_skips_unknown_tags_and_terminators() {
    let seen = std::cell::RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 2).unwrap();
    terminal
        .on_unknown_sequence(|_, sequence| {
            // Copy the content out; it is only borrowed for the callback.
            seen.borrow_mut().push(match sequence {
                UnknownSequence::Apc { content, truncated } => (None, content.to_vec(), truncated),
                UnknownSequence::Osc {
                    content,
                    truncated,
                    terminator,
                } => (Some(terminator), content.to_vec(), truncated),
            });
        })
        .unwrap();
    // `OSC + 1` and an OSC ending in `BEL + 1`, then APC and OSC as the
    // positive controls.
    terminal.vt_write(b"unknown:future");
    terminal.vt_write(b"unknown:osc-badterm");
    terminal.vt_write(b"unknown:apc");
    terminal.vt_write(b"unknown:osc");
    drop(terminal);
    assert_eq!(
        seen.into_inner(),
        [
            (None, b"payload".to_vec(), true),
            (Some(osc::Terminator::Bel), b"payload".to_vec(), false),
        ]
    );
}

/// The C trampoline declares `contents: ?[*]const ClipboardContent` and
/// sends `contents = NULL, contents_len = 0` for a write carrying no
/// representations (e.g. OSC 52 with an empty payload, the documented
/// "clear the clipboard" shape). `slice::from_raw_parts` requires a
/// non-null pointer even at length zero, so `contents()` used to be UB
/// here; it must yield an empty iterator so hosts can observe "clear".
#[test]
fn clipboard_write_with_no_representations() {
    let raw = ffi::ClipboardWrite {
        location: ffi::ClipboardLocation::STANDARD,
        contents: std::ptr::null(),
        contents_len: 0,
        ..ffi::ClipboardWrite::default()
    };
    // SAFETY: `raw` outlives the borrow, matching the callback contract.
    let write = unsafe { ClipboardWrite::from_raw(&raw) };
    assert_eq!(write.contents().count(), 0);
}

/// OSC 52 payloads are base64-decoded arbitrary bytes ("binary-safe" per
/// the C header), but `ClipboardContent` used to expose them as `&str`
/// built with `str::from_utf8_unchecked` in the sys crate, so decoding
/// the invalid `&str` entered unreachable code in std's UTF-8 decoder.
/// The data is exposed as `&[u8]` now; check it round-trips verbatim.
#[test]
fn clipboard_content_with_non_utf8_data() {
    // OSC 52 payload "//4=" base64-decodes to FF FE, which is not UTF-8.
    let data = [0xFF_u8, 0xFE];
    let raw = ffi::ClipboardContent {
        mime: ffi::String::from("text/plain".as_bytes()),
        data: ffi::String {
            ptr: data.as_ptr(),
            len: data.len(),
        },
    };
    // SAFETY: `data` outlives the borrow, matching the callback contract.
    let content = unsafe { ClipboardContent::from_raw(&raw) };
    assert_eq!(content.mime, b"text/plain");
    assert_eq!(content.data, &data);
}

/// The C API doesn't promise UTF-8 for `mime` either. It used to be
/// validated into a `&str`, with non-UTF-8 values replaced by
/// `application/octet-stream`; it is raw bytes now, so check a non-UTF-8
/// mime string comes back verbatim instead of being substituted.
#[test]
fn clipboard_content_with_non_utf8_mime() {
    let mime = [0xFF_u8, 0xFE];
    let data = *b"hello";
    let raw = ffi::ClipboardContent {
        mime: ffi::String {
            ptr: mime.as_ptr(),
            len: mime.len(),
        },
        data: ffi::String {
            ptr: data.as_ptr(),
            len: data.len(),
        },
    };
    // SAFETY: `mime` and `data` outlive the borrow, matching the
    // callback contract.
    let content = unsafe { ClipboardContent::from_raw(&raw) };
    assert_eq!(content.mime, &mime);
    assert_eq!(content.data, b"hello");
}
