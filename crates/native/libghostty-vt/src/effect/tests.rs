use super::*;
use crate::{RenderState, terminal::Boundary};
use std::{
    cell::{Cell, RefCell},
    mem::ManuallyDrop,
};

#[inline(never)]
fn build_terminal(callback_count: &RefCell<usize>) -> Terminal<'static, '_> {
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");

    terminal
        .on_device_attributes(move |_term| {
            *callback_count.borrow_mut() += 1;
            Some(DeviceAttributes {
                primary: PrimaryDeviceAttributes::new(
                    ConformanceLevel::VT220,
                    &[DeviceAttributeFeature::ANSI_COLOR],
                ),
                secondary: SecondaryDeviceAttributes {
                    device_type: DeviceType::VT220,
                    firmware_version: 1,
                    rom_cartridge: 0,
                },
                tertiary: TertiaryDeviceAttributes { unit_id: 0 },
            })
        })
        .expect("callback should register");

    terminal
}

/// Move a value into distinct heap storage with an explicit byte-for-byte
/// relocation so the test does not rely on optimizer or allocator behavior.
fn relocate_into_new_box<T>(value: T) -> (Box<T>, usize, usize) {
    // Keep the source allocation alive without running T's destructor.
    // We need the bytes to remain initialized until after the copy.
    let src = Box::new(ManuallyDrop::new(value));
    let src_addr = std::ptr::from_ref(&**src).cast::<T>() as usize;

    unsafe {
        let dst_layout = std::alloc::Layout::new::<T>();
        let dst_ptr = std::alloc::alloc(dst_layout).cast::<T>();
        if dst_ptr.is_null() {
            std::alloc::handle_alloc_error(dst_layout);
        }

        let dst_addr = dst_ptr as usize;
        assert_ne!(
            src_addr, dst_addr,
            "test setup failed: source and destination storage unexpectedly match"
        );

        // SAFETY: src points to a fully initialized T wrapped in
        // ManuallyDrop, dst points to distinct uninitialized storage for
        // exactly one T, and the regions do not overlap.
        std::ptr::copy_nonoverlapping(std::ptr::from_ref(&**src).cast::<T>(), dst_ptr, 1);

        // SAFETY: src was allocated as Box<ManuallyDrop<T>> and must be
        // freed without dropping T because ownership was transferred by
        // the raw byte copy above.
        std::alloc::dealloc(
            Box::into_raw(src).cast::<u8>(),
            std::alloc::Layout::new::<ManuallyDrop<T>>(),
        );

        // SAFETY: We just initialized dst_ptr by copying a valid T into it,
        // so it now owns exactly one initialized T allocation.
        (Box::from_raw(dst_ptr), src_addr, dst_addr)
    }
}

/// Explicitly relocate the Terminal into distinct storage, then verify the
/// callback still fires through the stable `VTable` userdata pointer.
#[test]
fn callbacks_survive_explicit_relocation() {
    let callback_count = RefCell::new(0usize);
    let terminal = build_terminal(&callback_count);
    let (mut terminal, addr_before, addr_after) = relocate_into_new_box(terminal);
    assert_ne!(addr_before, addr_after);

    // Primary DA request (CSI c) should invoke on_device_attributes.
    terminal.vt_write(b"\x1b[c");
    assert_eq!(*callback_count.borrow(), 1);
}

/// What a clipboard read callback observed about its request.
#[derive(Debug, Default, PartialEq, Eq)]
struct SeenRead {
    location: Option<ClipboardLocation>,
    mimes: Vec<Vec<u8>>,
    list: bool,
    name: Vec<u8>,
    granted: bool,
    can_remember: bool,
}

/// Feed `input` to a terminal whose clipboard read callback records the
/// request and hands it to `answer`, returning what was seen and what
/// the terminal wrote back to the pty.
///
/// Assertions happen outside the callback: a panic inside it would
/// abort the whole test binary instead of failing the test.
fn clipboard_read(input: &[u8], answer: impl Fn(ClipboardRead<'_>)) -> (Vec<SeenRead>, Vec<u8>) {
    let seen = RefCell::new(Vec::new());
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_pty_write(|_term, bytes| output.borrow_mut().extend_from_slice(bytes))
        .expect("callback should register");
    terminal
        .on_clipboard_read(|_term, request| {
            seen.borrow_mut().push(SeenRead {
                location: Some(request.location()),
                mimes: request.mimes().map(<[u8]>::to_vec).collect(),
                list: request.list(),
                name: request.name().to_vec(),
                granted: request.granted(),
                can_remember: request.can_remember(),
            });
            answer(request);
        })
        .expect("callback should register");
    terminal.vt_write(input);
    drop(terminal);
    (seen.into_inner(), output.into_inner())
}

#[test]
fn osc52_clipboard_read() {
    let (seen, output) = clipboard_read(b"\x1b]52;c;?\x1b\\", |request| {
        request
            .reply(Ok(&[ClipboardReplyContent::new(b"text/plain", b"hello")]))
            .finish();
    });
    assert_eq!(
        seen,
        [SeenRead {
            location: Some(ClipboardLocation::Standard),
            mimes: vec![b"text/plain".to_vec()],
            ..SeenRead::default()
        }]
    );
    assert_eq!(output, b"\x1b]52;c;aGVsbG8=\x1b\\");

    // Errors and missing replies both answer with an empty clipboard.
    let (_, output) = clipboard_read(b"\x1b]52;c;?\x1b\\", |request| {
        request.reply(Err(ClipboardReadError::Denied)).finish();
    });
    assert_eq!(output, b"\x1b]52;c;\x1b\\");
    let (_, output) = clipboard_read(b"\x1b]52;c;?\x1b\\", |_request| {});
    assert_eq!(output, b"\x1b]52;c;\x1b\\");
}

#[test]
fn osc5522_clipboard_read() {
    // Requests text/plain plus the listing ("."), from a program named
    // "app" without a password.
    let (seen, output) = clipboard_read(
        b"\x1b]5522;type=read:id=r1:name=YXBw;dGV4dC9wbGFpbiAu\x1b\\",
        |request| {
            request
                .reply(Ok(&[
                    ClipboardReplyContent::new(b"text/plain", b"hello"),
                    // Not requested, so it must be ignored.
                    ClipboardReplyContent::new(b"image/png", b"png"),
                ]))
                .with_available_mimes(&[
                    ClipboardMime::new(b"text/plain"),
                    ClipboardMime::new(b"image/png"),
                    // Not UTF-8: libghostty lists MIME types verbatim,
                    // so this must reach the program unchanged.
                    ClipboardMime::new(b"\xFF"),
                ])
                .finish();
        },
    );
    assert_eq!(
        seen,
        [SeenRead {
            location: Some(ClipboardLocation::Standard),
            mimes: vec![b"text/plain".to_vec()],
            list: true,
            name: b"app".to_vec(),
            ..SeenRead::default()
        }]
    );
    assert_eq!(
        output,
        concat!(
            "\x1b]5522;type=read:status=OK:id=r1\x1b\\",
            // "text/plain image/png \xFF\n"
            "\x1b]5522;type=read:status=DATA:id=r1:mime=Lg==;dGV4dC9wbGFpbiBpbWFnZS9wbmcg/wo=\x1b\\",
            "\x1b]5522;type=read:status=DATA:id=r1:mime=dGV4dC9wbGFpbg==;aGVsbG8=\x1b\\",
            "\x1b]5522;type=read:status=DONE:id=r1\x1b\\",
        )
        .as_bytes()
    );

    // Errors map to protocol statuses, and a missing reply is EPERM.
    let (_, output) = clipboard_read(
        b"\x1b]5522;type=read:id=r2;dGV4dC9wbGFpbg==\x1b\\",
        |request| request.reply(Err(ClipboardReadError::Busy)).finish(),
    );
    assert_eq!(output, b"\x1b]5522;type=read:status=EBUSY:id=r2\x1b\\");
    let (_, output) = clipboard_read(
        b"\x1b]5522;type=read:id=r3;dGV4dC9wbGFpbg==\x1b\\",
        |_request| {},
    );
    assert_eq!(output, b"\x1b]5522;type=read:status=EPERM:id=r3\x1b\\");
}

#[test]
fn osc5522_clipboard_read_remembers_password_grants() {
    // Two reads from "app" with the same password ("secret"): remembering
    // the first grant makes the second arrive already granted. Per the
    // spec, a password without a name is no password.
    let read = "\x1b]5522;type=read:id=a:name=YXBw:pw=c2VjcmV0;dGV4dC9wbGFpbg==\x1b\\";
    let (seen, _) = clipboard_read(read.repeat(2).as_bytes(), |request| {
        request
            .reply(Ok(&[ClipboardReplyContent::new(b"text/plain", b"hi")]))
            .with_remember(true)
            .finish();
    });
    let grants: Vec<_> = seen.iter().map(|s| (s.can_remember, s.granted)).collect();
    assert_eq!(grants, [(true, false), (true, true)]);
}

#[test]
fn clipboard_read_empty_reply_contents() {
    // Empty MIME and data strings hand C dangling non-null pointers with
    // length 0. An empty representation produces no DATA packets, which
    // is how the protocol reports an unavailable type.
    let (_, output) = clipboard_read(
        b"\x1b]5522;type=read:id=e;dGV4dC9wbGFpbg==\x1b\\",
        |request| {
            request
                .reply(Ok(&[
                    ClipboardReplyContent::new(b"", b""),
                    ClipboardReplyContent::new(b"text/plain", b""),
                ]))
                .with_available_mimes(&[ClipboardMime::new(b"")])
                .finish();
        },
    );
    assert_eq!(
        output,
        concat!(
            "\x1b]5522;type=read:status=OK:id=e\x1b\\",
            "\x1b]5522;type=read:status=DONE:id=e\x1b\\",
        )
        .as_bytes()
    );

    // OSC 52 has no text representation to use, so the clipboard is empty.
    let (_, output) = clipboard_read(b"\x1b]52;c;?\x1b\\", |request| {
        request
            .reply(Ok(&[ClipboardReplyContent::new(b"", b"")]))
            .finish();
    });
    assert_eq!(output, b"\x1b]52;c;\x1b\\");
}

#[test]
fn osc5522_clipboard_read_errors() {
    for (error, status) in [
        (ClipboardReadError::Denied, "EPERM"),
        (ClipboardReadError::Unsupported, "ENOSYS"),
        (ClipboardReadError::Busy, "EBUSY"),
        (ClipboardReadError::IoError, "EIO"),
    ] {
        let (_, output) = clipboard_read(
            b"\x1b]5522;type=read:id=x;dGV4dC9wbGFpbg==\x1b\\",
            |request| request.reply(Err(error)).finish(),
        );
        let expected = format!("\x1b]5522;type=read:status={status}:id=x\x1b\\");
        assert_eq!(output, expected.as_bytes(), "{error:?}");
    }
}

#[test]
fn clipboard_read_primary_location() {
    let reply = |request: ClipboardRead<'_>| {
        request
            .reply(Ok(&[ClipboardReplyContent::new(b"text/plain", b"hello")]))
            .finish();
    };

    let (seen, output) = clipboard_read(b"\x1b]52;p;?\x1b\\", reply);
    assert_eq!(seen[0].location, Some(ClipboardLocation::Primary));
    assert_eq!(output, b"\x1b]52;p;aGVsbG8=\x1b\\");

    let (seen, output) = clipboard_read(
        b"\x1b]5522;type=read:loc=primary:id=p;dGV4dC9wbGFpbg==\x1b\\",
        reply,
    );
    assert_eq!(seen[0].location, Some(ClipboardLocation::Primary));
    assert_eq!(
        output,
        concat!(
            "\x1b]5522;type=read:status=OK:loc=primary:id=p\x1b\\",
            "\x1b]5522;type=read:status=DATA:id=p:mime=dGV4dC9wbGFpbg==;aGVsbG8=\x1b\\",
            "\x1b]5522;type=read:status=DONE:id=p\x1b\\",
        )
        .as_bytes()
    );
}

// The next test reaches simdutf, which libghostty-vt DLLs on Windows
// used to crash in, since their C++ global constructors never ran. Pure
// ASCII never reaches it.
#[test]
fn clipboard_write_decodes_base64() {
    let written = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 3).unwrap();
    terminal
        .on_clipboard_write(|_, request| {
            // Record rather than assert here: a panic in a callback
            // aborts the whole test binary.
            for content in request.contents() {
                written.borrow_mut().push(content.data.to_vec());
            }
            request.reply(Ok(())).finish();
        })
        .unwrap();

    terminal.vt_write(b"\x1b]52;c;//4=\x1b\\");
    assert_eq!(*written.borrow(), [vec![0xff, 0xfe]]);
}

#[test]
fn osc5522_clipboard_read_targets_only() {
    // A read for only the targets listing (payload "." = "Lg==") carries
    // no MIME types, so libghostty hands the callback `mimes = NULL,
    // mimes_len = 0`. The first read records a grant for the password;
    // the listing-only read must still arrive ungranted (it is
    // prompt-exempt and never consults grants), and the follow-up data
    // read still sees the grant.
    let remember = "\x1b]5522;type=read:id=a:name=YXBw:pw=c2VjcmV0;dGV4dC9wbGFpbg==\x1b\\";
    let list = "\x1b]5522;type=read:id=l:name=YXBw:pw=c2VjcmV0;Lg==\x1b\\";
    let input = [remember, list, remember].concat();
    let (seen, output) = clipboard_read(input.as_bytes(), |request| {
        // Empty slices hand C dangling non-null pointers with length 0.
        request.reply(Ok(&[])).with_remember(true).finish();
    });
    let observed: Vec<_> = seen
        .iter()
        .map(|s| (s.mimes.len(), s.list, s.granted))
        .collect();
    assert_eq!(
        observed,
        [(1, false, false), (0, true, false), (1, false, true)]
    );

    // An empty listing is a DATA packet with no payload.
    let listing = concat!(
        "\x1b]5522;type=read:status=OK:id=l\x1b\\",
        "\x1b]5522;type=read:status=DATA:id=l:mime=Lg==\x1b\\",
        "\x1b]5522;type=read:status=DONE:id=l\x1b\\",
    );
    let output = String::from_utf8(output).expect("responses are ASCII");
    assert!(output.contains(listing), "{output:?}");
}

#[test]
fn clipboard_write_max_bytes_bounds_kitty_writes() {
    let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
    let default = terminal.clipboard_write_max_bytes().unwrap();
    assert_eq!(default, 64 * 1024 * 1024);
    terminal.set_clipboard_write_max_bytes(Some(4)).unwrap();
    assert_eq!(terminal.clipboard_write_max_bytes().unwrap(), 4);
    terminal.set_clipboard_write_max_bytes(None).unwrap();
    assert_eq!(terminal.clipboard_write_max_bytes().unwrap(), default);

    // A 5-byte ("Hello") OSC 5522 write transaction.
    let write = concat!(
        "\x1b]5522;type=write:id=c1\x1b\\",
        "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;SGVsbA==\x1b\\",
        "\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;bw==\x1b\\",
        "\x1b]5522;type=wdata\x1b\\",
    );
    let run = |limit| {
        let written = RefCell::new(Vec::new());
        let output = RefCell::new(Vec::new());
        let mut terminal = Terminal::new(8, 2).expect("terminal should initialize");
        terminal
            .on_pty_write(|_term, bytes| output.borrow_mut().extend_from_slice(bytes))
            .unwrap()
            .on_clipboard_write(|_term, request| {
                written
                    .borrow_mut()
                    .extend(request.contents().map(|c| c.data.to_vec()));
                request.reply(Ok(())).finish();
            })
            .unwrap()
            .set_clipboard_write_max_bytes(Some(limit))
            .unwrap();
        terminal.vt_write(write.as_bytes());
        drop(terminal);
        (output.into_inner(), written.into_inner())
    };

    // Exceeding the limit fails the transaction and never reaches the callback.
    let (output, written) = run(4);
    assert_eq!(output, b"\x1b]5522;type=write:status=EFBIG:id=c1\x1b\\");
    assert_eq!(written, [] as [Vec<u8>; 0]);

    let (output, written) = run(5);
    assert_eq!(output, b"\x1b]5522;type=write:status=DONE:id=c1\x1b\\");
    assert_eq!(written, [b"Hello".to_vec()]);
}

#[test]
fn render_hold_reports_start_and_end_in_pairs() {
    // Mirrors upstream's "set render_hold callback" test in
    // src/terminal/c/terminal.zig.
    let events = RefCell::new(Vec::new());
    let take = || std::mem::take(&mut *events.borrow_mut());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_render_hold(|_term, held| events.borrow_mut().push(held))
        .expect("callback should register");

    // A set during a hold and a reset without a hold are ignored.
    terminal.vt_write(b"\x1b[?2026h\x1b[?2026hA\x1b[?2026l\x1b[?2026l");
    assert_eq!(take(), [true, false]);

    // Neither a reset nor a resize reports anything without a hold.
    terminal.reset();
    terminal
        .resize(100, 30, 8, 16)
        .expect("resize should succeed");
    assert_eq!(take(), []);

    // Reset and resize end an active hold, and so does a resize that
    // keeps the dimensions: upstream turns synchronized output off
    // before it checks whether the grid size changed.
    terminal.vt_write(b"\x1b[?2026h");
    terminal.reset();
    terminal.reset();
    terminal.vt_write(b"\x1b[?2026h");
    terminal
        .resize(80, 24, 8, 16)
        .expect("resize should succeed");
    terminal.vt_write(b"\x1b[?2026h");
    terminal
        .resize(80, 24, 8, 16)
        .expect("resize should succeed");
    assert_eq!(take(), [true, false, true, false, true, false]);
    assert!(!terminal.mode(Mode::SYNC_OUTPUT).unwrap());

    // A resize that fails leaves the mode, and so the hold, in place.
    terminal.vt_write(b"\x1b[?2026h");
    assert!(terminal.resize(0, 24, 8, 16).is_err());
    assert!(terminal.mode(Mode::SYNC_OUTPUT).unwrap());
    terminal.vt_write(b"\x1b[?2026l");
    assert_eq!(take(), [true, false]);

    // Changing the mode ourselves, e.g. when a hold times out, is never
    // reported in either direction. The hold is simply over, so the
    // callback sees `true` without a matching `false`.
    terminal.vt_write(b"\x1b[?2026h");
    terminal
        .set_mode(Mode::SYNC_OUTPUT, false)
        .expect("mode should be settable");
    assert!(!terminal.mode(Mode::SYNC_OUTPUT).unwrap());
    terminal
        .set_mode(Mode::SYNC_OUTPUT, true)
        .expect("mode should be settable")
        .set_mode(Mode::SYNC_OUTPUT, false)
        .expect("mode should be settable");
    assert_eq!(take(), [true]);
    // ...and the program can start a new hold afterwards.
    terminal.vt_write(b"\x1b[?2026h");
    assert_eq!(take(), [true]);
}

/// Read the text of the first row of a render state snapshot.
fn first_row_text(snapshot: &crate::render::Snapshot<'_, '_>) -> Result<String> {
    let mut rows = crate::render::RowIterator::new()?;
    let mut cells = crate::render::CellIterator::new()?;
    let mut row_iter = rows.update(snapshot)?;
    let Some(row) = row_iter.next() else {
        return Ok(String::new());
    };
    let mut cell_iter = cells.update(row)?;
    let mut text = String::new();
    while let Some(cell) = cell_iter.next() {
        text.extend(cell.graphemes()?);
    }
    Ok(text)
}

#[test]
fn render_hold_captures_frame_before_hold() {
    // A renderer that refreshes its render state whenever a hold starts
    // or ends, recording the first row it captured each time. Failures
    // are recorded as `None` instead of panicking, since a panic here
    // would abort the whole test binary.
    let render_state = RefCell::new(RenderState::new().expect("render state should initialize"));
    let frames = RefCell::new(Vec::new());
    let take = || std::mem::take(&mut *frames.borrow_mut());
    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");
    terminal
        .on_render_hold(|term, held| {
            let text = render_state.try_borrow_mut().ok().and_then(|mut state| {
                let snapshot = state.update(term).ok()?;
                first_row_text(&snapshot).ok()
            });
            frames.borrow_mut().push((held, text));
        })
        .expect("callback should register");

    // The hold starts before `B` is processed, even though it's in the
    // same write, so the captured frame only has `A`.
    terminal.vt_write(b"A\x1b[?2026hB");
    assert_eq!(take(), [(true, Some("A".to_owned()))]);
    // The terminal itself has moved on, though.
    {
        let mut state = render_state.borrow_mut();
        let snapshot = state.update(&terminal).expect("render state should update");
        assert_eq!(first_row_text(&snapshot).unwrap(), "AB");
    }
    terminal.vt_write(b"\x1b[?2026l");
    assert_eq!(take(), [(false, Some("AB".to_owned()))]);

    // Updating the render state also works when the hold ends from
    // `resize` and `reset`, which invoke the callback while the outer
    // call holds `&mut Terminal`.
    terminal.vt_write(b"\x1b[?2026hC");
    terminal
        .resize(100, 30, 8, 16)
        .expect("resize should succeed");
    assert_eq!(
        take(),
        [
            (true, Some("AB".to_owned())),
            (false, Some("ABC".to_owned()))
        ]
    );
    terminal.vt_write(b"\x1b[?2026hD");
    terminal.reset();
    assert_eq!(
        take(),
        [(true, Some("ABC".to_owned())), (false, Some(String::new()))]
    );
}

#[test]
fn unknown_sequences_are_reported() {
    use osc::Terminator::{Bel, St};

    let seen = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 2).unwrap();
    terminal
        .on_unknown_sequence(|_term, sequence| {
            // Record rather than assert: a panic in a callback aborts the
            // whole test binary.
            seen.borrow_mut().push(match sequence {
                UnknownSequence::Apc {
                    content, truncated, ..
                } => (content.to_vec(), truncated, None),
                UnknownSequence::Osc {
                    content,
                    truncated,
                    terminator,
                    ..
                } => (content.to_vec(), truncated, Some(terminator)),
            });
        })
        .unwrap();
    // Registration alone leaves reporting disabled.
    terminal.vt_write(b"\x1b_unknown\x1b\\");
    terminal.set_unknown_max_bytes(4).unwrap();
    terminal.vt_write(b"\x1b_unknown\x1b\\");
    terminal.vt_write(b"\x1b]7400;status=busy\x07");
    terminal.set_unknown_max_bytes(64).unwrap();
    terminal.vt_write(b"\x1b_unknown\x1b\\");
    terminal.vt_write(b"\x1b]7400;status=busy\x1b\\");
    // Numbers libghostty-vt implements are never reported, even with no
    // callback for them: OSC 7501 is program status, OSC 2 the title.
    terminal.vt_write(b"\x1b]7501;state=working\x1b\\");
    terminal.vt_write(b"\x1b]2;title\x07");
    drop(terminal);
    assert_eq!(
        seen.into_inner(),
        [
            (b"unkn".to_vec(), true, None),
            (b"7400".to_vec(), true, Some(Bel)),
            (b"unknown".to_vec(), false, None),
            (b"7400;status=busy".to_vec(), false, Some(St)),
        ]
    );
}

/// Send an OSC 2 title sequence, then verify `term.title()` returns the
/// correct value inside the `on_title_changed` callback.
#[test]
fn title_changed_callback_returns_correct_title() {
    // The callback bound on `on_title_changed` is `'cb`, not `'static`,
    // so the closure can borrow stack locals directly – no Rc needed.
    let captured_title: RefCell<Vec<u8>> = RefCell::new(Vec::new());
    let callback_count: Cell<usize> = Cell::new(0);

    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");

    terminal
        .on_title_changed(|term| {
            callback_count.set(callback_count.get() + 1);
            let title = term
                .title()
                .expect("title() should succeed inside callback");
            *captured_title.borrow_mut() = title.to_owned();
        })
        .expect("callback should register");

    // OSC 2 (set title) should invoke on_title_changed.
    terminal.vt_write(b"\x1b]2;Hello Effects\x1b\\");
    assert_eq!(callback_count.get(), 1);
    assert_eq!(*captured_title.borrow(), b"Hello Effects");

    // A second title change should fire the callback again.
    terminal.vt_write(b"\x1b]2;Second Title\x1b\\");
    assert_eq!(callback_count.get(), 2);
    assert_eq!(*captured_title.borrow(), b"Second Title");
}

/// Send an OSC 7 current-directory sequence, then verify `term.pwd()`
/// returns the correct value inside the `on_pwd_changed` callback.
#[test]
fn pwd_changed_callback_returns_correct_pwd() {
    let captured_pwd: RefCell<Vec<u8>> = RefCell::new(Vec::new());
    let callback_count: Cell<usize> = Cell::new(0);

    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");

    terminal
        .on_pwd_changed(|term| {
            callback_count.set(callback_count.get() + 1);
            let pwd = term.pwd().expect("pwd() should succeed inside callback");
            *captured_pwd.borrow_mut() = pwd.to_owned();
        })
        .expect("callback should register");

    terminal.vt_write(b"\x1b]7;file://localhost/tmp/project\x1b\\");
    assert_eq!(callback_count.get(), 1);
    assert_eq!(*captured_pwd.borrow(), b"file://localhost/tmp/project");

    terminal.vt_write(b"\x1b]7;file://localhost/tmp/other\x1b\\");
    assert_eq!(callback_count.get(), 2);
    assert_eq!(*captured_pwd.borrow(), b"file://localhost/tmp/other");

    // libghostty stores the pwd bytes as-is, so non-UTF-8 input must come
    // back verbatim instead of being rejected.
    terminal.vt_write(b"\x1b]7;file://localhost/tmp/\xff\x1b\\");
    assert_eq!(callback_count.get(), 3);
    assert_eq!(*captured_pwd.borrow(), b"file://localhost/tmp/\xff");
}

/// Only a full reset sent by the program (RIS) fires `on_reset`, and the
/// terminal has already reset itself by then.
#[test]
fn reset_callback_fires_only_on_ris() {
    let callback_count: Cell<usize> = Cell::new(0);
    let title_in_callback: RefCell<Option<Vec<u8>>> = RefCell::new(None);

    let mut terminal = Terminal::new(80, 24).expect("terminal should initialize");

    terminal
        .on_reset(|term| {
            callback_count.set(callback_count.get() + 1);
            // Record rather than assert here: a panic in a callback
            // aborts the whole test binary.
            *title_in_callback.borrow_mut() = term.title().ok().map(<[u8]>::to_owned);
        })
        .expect("callback should register");

    // Set a title first so we can tell whether RIS already cleared it
    // when the callback ran, as upstream documents.
    terminal.vt_write(b"\x1b]2;Before Reset\x1b\\");
    assert_eq!(terminal.title().unwrap(), b"Before Reset");
    // A progress report and a program status report fire their own
    // callbacks, and RIS fires both again just before this one. Sending
    // them here catches this callback being registered under either
    // sibling's option instead.
    terminal.vt_write(b"\x1b]9;4;1;50\x1b\\");
    terminal.vt_write(b"\x1b]7501;state=working:id=build\x1b\\");
    assert_eq!(callback_count.get(), 0);
    terminal.vt_write(b"\x1bc");
    assert_eq!(callback_count.get(), 1);
    assert_eq!(*title_in_callback.borrow(), Some(Vec::new()));

    // `vt_write_until` feeds the same stream, so it fires too.
    terminal.vt_write(b"\x1b");
    terminal.vt_write_until(b"c", Boundary::GROUND).unwrap();
    assert_eq!(callback_count.get(), 2);

    // A soft reset (DECSTR) doesn't count as a full reset.
    terminal.vt_write(b"\x1b[!p");
    assert_eq!(callback_count.get(), 2);

    // Upstream's `ghostty_terminal_reset` resets the terminal directly
    // and only the stream handling `ESC c` calls the callback.
    terminal.reset();
    assert_eq!(callback_count.get(), 2);
}

/// OSC 9 and OSC 777 carry the program's raw bytes, which libghostty
/// passes on unvalidated. They used to be exposed as `&str`.
#[test]
fn desktop_notifications_are_not_assumed_to_be_utf8() {
    let seen = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 3).unwrap();
    terminal
        .on_desktop_notification(|_, notification| {
            seen.borrow_mut()
                .push((notification.title().to_vec(), notification.body().to_vec()));
        })
        .unwrap();
    terminal.vt_write(b"\x1b]9;\xff\xfe\x07");
    terminal.vt_write(b"\x1b]777;notify;\xc3\x28;ok\x07");
    assert_eq!(
        *seen.borrow(),
        [
            (b"".to_vec(), b"\xff\xfe".to_vec()),
            (b"\xc3\x28".to_vec(), b"ok".to_vec()),
        ]
    );
}

/// What a program status callback observed about one report, copied
/// out since the report is only valid during the callback.
///
/// `state` and `kind` are `None` when the raw value didn't convert, so
/// that shows up as a failed comparison outside the callback.
#[derive(Debug, PartialEq, Eq)]
struct SeenStatus {
    state: Option<ProgramStatusState>,
    kind: Option<ProgramStatusKind>,
    progress: Option<u8>,
    id: Vec<u8>,
    app: Vec<u8>,
    title: Vec<u8>,
    message: Vec<u8>,
}

impl SeenStatus {
    /// A report with only `state` set, as upstream fills in every
    /// value the program didn't send.
    fn bare(state: ProgramStatusState) -> Self {
        Self {
            state: Some(state),
            kind: Some(ProgramStatusKind::None),
            progress: None,
            id: Vec::new(),
            app: Vec::new(),
            title: Vec::new(),
            message: Vec::new(),
        }
    }
}

/// Feed `input` to a terminal with a program status callback, returning
/// the reports it saw and what the terminal wrote back to the pty.
///
/// Assertions happen outside the callback: a panic inside it would
/// abort the whole test binary instead of failing the test.
fn program_status(input: &[u8]) -> (Vec<SeenStatus>, Vec<u8>) {
    let seen = RefCell::new(Vec::new());
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 3).unwrap();
    terminal
        .on_pty_write(|_, bytes| output.borrow_mut().extend_from_slice(bytes))
        .unwrap()
        .on_program_status(|_, report| {
            seen.borrow_mut().push(SeenStatus {
                state: report.state().ok(),
                kind: report.kind().ok(),
                progress: report.progress(),
                id: report.id().to_vec(),
                app: report.app().to_vec(),
                title: report.title().to_vec(),
                message: report.message().to_vec(),
            });
        })
        .unwrap();
    terminal.vt_write(input);
    drop(terminal);
    (seen.into_inner(), output.into_inner())
}

#[test]
fn program_status_delivers_every_field() {
    // title is "Plan" and msg is "Apply?", both base64.
    let (seen, output) = program_status(
        b"\x1b]7501;state=blocked:kind=permission:progress=40:id=a/b\
          :app=terraform:title=UGxhbg==:msg=QXBwbHk/\x07",
    );
    assert_eq!(
        seen,
        [SeenStatus {
            state: Some(ProgramStatusState::Blocked),
            kind: Some(ProgramStatusKind::Permission),
            progress: Some(40),
            id: b"a/b".to_vec(),
            app: b"terraform".to_vec(),
            title: b"Plan".to_vec(),
            message: b"Apply?".to_vec(),
        }]
    );
    assert_eq!(output, [] as [u8; 0]);
}

#[test]
fn program_status_leaves_unsent_values_empty() {
    // The example from the upstream docs: no progress means the work is
    // indeterminate, and no id means the root record.
    let (seen, _) =
        program_status(b"\x1b]7501;state=blocked:kind=permission:app=terraform:msg=QXBwbHk/\x1b\\");
    assert_eq!(
        seen,
        [SeenStatus {
            kind: Some(ProgramStatusKind::Permission),
            app: b"terraform".to_vec(),
            message: b"Apply?".to_vec(),
            ..SeenStatus::bare(ProgramStatusState::Blocked)
        }]
    );

    let (seen, _) = program_status(b"\x1b]7501;state=done\x1b\\");
    assert_eq!(seen, [SeenStatus::bare(ProgramStatusState::Done)]);
}

#[test]
fn program_status_progress_and_kind_follow_state() {
    let (seen, _) = program_status(
        &[
            // 0 is a real percentage, not "no progress".
            &b"\x1b]7501;state=working:progress=0\x07"[..],
            b"\x1b]7501;state=working:progress=100\x07",
            // Out of range reads as no percentage.
            b"\x1b]7501;state=working:progress=101\x07",
            // Progress and kind only count for the states that use them.
            b"\x1b]7501;state=idle:progress=50:kind=question\x07",
            b"\x1b]7501;state=blocked:kind=auth\x07",
            // A kind libghostty doesn't know reads as none.
            b"\x1b]7501;state=blocked:kind=telepathy\x07",
        ]
        .concat(),
    );
    assert_eq!(
        seen,
        [
            SeenStatus {
                progress: Some(0),
                ..SeenStatus::bare(ProgramStatusState::Working)
            },
            SeenStatus {
                progress: Some(100),
                ..SeenStatus::bare(ProgramStatusState::Working)
            },
            SeenStatus::bare(ProgramStatusState::Working),
            SeenStatus::bare(ProgramStatusState::Idle),
            SeenStatus {
                kind: Some(ProgramStatusKind::Auth),
                ..SeenStatus::bare(ProgramStatusState::Blocked)
            },
            SeenStatus::bare(ProgramStatusState::Blocked),
        ]
    );
}

#[test]
fn program_status_drops_invalid_reports() {
    // An unknown state and a bad id each discard the whole report.
    let (seen, output) =
        program_status(b"\x1b]7501;state=sleeping\x07\x1b]7501;state=idle:id=a//b\x07");
    assert_eq!(seen, [] as [SeenStatus; 0]);
    assert_eq!(output, [] as [u8; 0]);
}

#[test]
fn program_status_clears_every_record_on_full_reset() {
    let (seen, _) = program_status(b"\x1b]7501;state=error:id=x\x07\x1bc");
    assert_eq!(
        seen,
        [
            SeenStatus {
                id: b"x".to_vec(),
                ..SeenStatus::bare(ProgramStatusState::Error)
            },
            SeenStatus::bare(ProgramStatusState::Clear),
        ]
    );
}

#[test]
fn program_status_is_not_cleared_by_reset() {
    // Upstream's `ghostty_terminal_reset` only resets the terminal; the
    // clear report comes from the stream handling `ESC c`.
    let seen = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 3).unwrap();
    terminal
        .on_program_status(|_, report| {
            seen.borrow_mut()
                .push((report.state().ok(), report.id().to_vec()));
        })
        .unwrap();

    terminal.vt_write(b"\x1b]7501;state=error:id=x\x07");
    assert_eq!(
        seen.take(),
        [(Some(ProgramStatusState::Error), b"x".to_vec())]
    );

    terminal.reset();
    assert!(seen.borrow().is_empty());

    terminal.vt_write(b"\x1bc");
    assert_eq!(seen.take(), [(Some(ProgramStatusState::Clear), Vec::new())]);
}

#[test]
fn program_status_query_is_answered_only_with_a_callback() {
    const REPLY: &[u8] =
        b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth";

    // The reply uses the same terminator as the query, and the query
    // itself is not a report.
    let (seen, output) = program_status(b"\x1b]7501;?\x1b\\\x1b]7501;?\x07");
    assert_eq!(seen, [] as [SeenStatus; 0]);
    assert_eq!(output, [REPLY, b"\x1b\\", REPLY, b"\x07"].concat());

    // Without the callback the query goes unanswered, so the program
    // sees the protocol as unsupported.
    let output = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 3).unwrap();
    terminal
        .on_pty_write(|_, bytes| output.borrow_mut().extend_from_slice(bytes))
        .unwrap();
    terminal.vt_write(b"\x1b]7501;?\x1b\\");
    drop(terminal);
    assert_eq!(output.into_inner(), [] as [u8; 0]);
}

/// What a semantic prompt callback observed about one event, copied out
/// since the event is only valid during the callback.
///
/// `kind` and `prompt_kind` are `None` when the raw value didn't
/// convert, so that shows up as a failed comparison outside the
/// callback.
#[derive(Debug, PartialEq, Eq)]
struct SeenPrompt {
    kind: Option<SemanticPromptKind>,
    prompt_kind: Option<PromptKind>,
    exit_code: Option<i32>,
    command: Vec<u8>,
    error: Vec<u8>,
}

impl SeenPrompt {
    /// An event with only `kind` set, as upstream leaves every other
    /// field zero or empty (and `prompt_kind` primary) unless the kind
    /// carries it.
    fn bare(kind: SemanticPromptKind) -> Self {
        Self {
            kind: Some(kind),
            prompt_kind: Some(PromptKind::Primary),
            exit_code: None,
            command: Vec::new(),
            error: Vec::new(),
        }
    }
}

/// Feed `input` to a terminal with a semantic prompt callback, returning
/// the events it saw.
///
/// Assertions happen outside the callback: a panic inside it would
/// abort the whole test binary instead of failing the test.
fn semantic_prompt(input: &[u8]) -> Vec<SeenPrompt> {
    let seen = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 3).unwrap();
    terminal
        .on_semantic_prompt(|_, event| {
            seen.borrow_mut().push(SeenPrompt {
                kind: event.kind().ok(),
                prompt_kind: event.prompt_kind().ok(),
                exit_code: event.exit_code(),
                command: event.command().to_vec(),
                error: event.error().to_vec(),
            });
        })
        .unwrap();
    terminal.vt_write(input);
    drop(terminal);
    seen.into_inner()
}

#[test]
fn semantic_prompt_reports_each_command_step() {
    // Mirrors upstream's "set semantic_prompt callback" test in
    // src/terminal/c/terminal.zig, plus a few cases from the stream
    // handler test: OSC 133 A/P/N start a prompt (P's `k=` picks right,
    // continuation or secondary, and an unknown kind falls back to
    // primary), B/I start input, C starts output with a percent-encoded
    // `cmdline_url`, and D ends the command with an optional exit code
    // and `err=`.
    let seen = semantic_prompt(
        b"\x1b]133;A\x07\
          \x1b]133;P;k=r\x07\
          \x1b]133;P;k=c\x07\
          \x1b]133;P;k=s\x07\
          \x1b]133;P;k=x\x07\
          \x1b]133;N\x07\
          \x1b]133;B\x07\
          \x1b]133;I\x07\
          \x1b]133;C;cmdline_url=ls%20-la\x07\
          \x1b]133;D;0\x07\
          \x1b]133;D;-1;err=boom\x07\
          \x1b]133;D\x07",
    );
    assert_eq!(
        seen,
        [
            SeenPrompt::bare(SemanticPromptKind::PromptStart),
            SeenPrompt {
                prompt_kind: Some(PromptKind::Right),
                ..SeenPrompt::bare(SemanticPromptKind::PromptStart)
            },
            SeenPrompt {
                prompt_kind: Some(PromptKind::Continuation),
                ..SeenPrompt::bare(SemanticPromptKind::PromptStart)
            },
            SeenPrompt {
                prompt_kind: Some(PromptKind::Secondary),
                ..SeenPrompt::bare(SemanticPromptKind::PromptStart)
            },
            SeenPrompt::bare(SemanticPromptKind::PromptStart),
            SeenPrompt::bare(SemanticPromptKind::PromptStart),
            SeenPrompt::bare(SemanticPromptKind::InputStart),
            SeenPrompt::bare(SemanticPromptKind::InputStart),
            SeenPrompt {
                command: b"ls -la".to_vec(),
                ..SeenPrompt::bare(SemanticPromptKind::OutputStart)
            },
            // 0 is a real exit code, distinct from "not reported".
            SeenPrompt {
                exit_code: Some(0),
                ..SeenPrompt::bare(SemanticPromptKind::CommandEnd)
            },
            SeenPrompt {
                exit_code: Some(-1),
                error: b"boom".to_vec(),
                ..SeenPrompt::bare(SemanticPromptKind::CommandEnd)
            },
            SeenPrompt::bare(SemanticPromptKind::CommandEnd),
        ]
    );
}

#[test]
fn semantic_prompt_command_is_raw_bytes() {
    // Percent-decoding can produce any bytes, and upstream makes no
    // UTF-8 promise, so non-UTF-8 command lines come through untouched.
    // An undecodable command line and a fresh line alone (OSC 133 L,
    // layout rather than a command step) are covered too.
    let seen = semantic_prompt(
        b"\x1b]133;C;cmdline_url=%ff%fe\x07\
          \x1b]133;C;cmdline='bad\x07\
          \x1b]133;L\x07",
    );
    assert_eq!(
        seen,
        [
            SeenPrompt {
                command: b"\xff\xfe".to_vec(),
                ..SeenPrompt::bare(SemanticPromptKind::OutputStart)
            },
            SeenPrompt::bare(SemanticPromptKind::OutputStart),
        ]
    );
}

/// Feed `input` to an 80x24 terminal with a resize window callback,
/// returning the requests it saw and the terminal's size afterwards as
/// `(cols, rows)`.
///
/// Assertions happen outside the callback: a panic inside it would
/// abort the whole test binary instead of failing the test.
fn resize_window(input: &[u8]) -> (Vec<ResizeWindow>, (u16, u16)) {
    let seen = RefCell::new(Vec::new());
    let mut terminal = Terminal::new(80, 24).unwrap();
    terminal
        .on_resize_window(|_, request| seen.borrow_mut().push(request))
        .unwrap();
    terminal.vt_write(input);
    let size = (terminal.cols().unwrap(), terminal.rows().unwrap());
    drop(terminal);
    (seen.into_inner(), size)
}

#[test]
fn resize_window_delivers_rows_then_columns() {
    let (seen, size) = resize_window(b"\x1b[8;30;100t");
    // Asymmetric values catch a swapped rows/columns mapping.
    assert_eq!(
        seen,
        [ResizeWindow::Grid {
            rows: NonZeroU16::new(30),
            columns: NonZeroU16::new(100),
        }]
    );
    // The request alone doesn't resize the terminal.
    assert_eq!(size, (80, 24));
}

#[test]
fn resize_window_reports_omitted_and_zero_params_as_none() {
    // Upstream can't tell an explicit 0 from an omitted parameter, and
    // both mean "keep the current size" for that dimension.
    let (seen, size) = resize_window(b"\x1b[8;;120t\x1b[8;30t\x1b[8t\x1b[8;0;0t");
    assert_eq!(
        seen,
        [
            ResizeWindow::Grid {
                rows: None,
                columns: NonZeroU16::new(120),
            },
            ResizeWindow::Grid {
                rows: NonZeroU16::new(30),
                columns: None,
            },
            ResizeWindow::Grid {
                rows: None,
                columns: None,
            },
            ResizeWindow::Grid {
                rows: None,
                columns: None,
            },
        ]
    );
    assert_eq!(size, (80, 24));
}

#[test]
fn resize_window_from_raw_skips_unknown_tags() {
    let mut raw = ffi::TerminalResizeWindow {
        tag: ffi::TerminalResizeWindowTag::GRID,
        ..Default::default()
    };
    raw.value.grid = ffi::TerminalResizeWindowGrid {
        rows: 30,
        columns: 100,
    };
    assert_eq!(
        // SAFETY: `raw` is a live local with the tag and `grid` written.
        unsafe { ResizeWindow::from_raw(&raw const raw) },
        Some(ResizeWindow::Grid {
            rows: NonZeroU16::new(30),
            columns: NonZeroU16::new(100),
        })
    );

    // A kind added upstream later has no Rust value. That the trampoline
    // then skips the closure is checked by the miri mock in
    // `miri_soundness::resize_window_skips_unknown_tags`.
    raw.tag = ffi::TerminalResizeWindowTag::GRID + 1;
    // SAFETY: Ditto; an unknown tag makes `from_raw` read nothing else.
    assert_eq!(unsafe { ResizeWindow::from_raw(&raw const raw) }, None);
}

#[test]
fn unknown_sequence_from_raw_skips_unknown_tags_and_terminators() {
    let apc_bytes = *b"Gf=100";
    let osc_bytes = *b"7400;status=busy";
    let mut raw = ffi::TerminalUnknownSequence {
        tag: ffi::TerminalUnknownSequenceTag::APC,
        ..Default::default()
    };
    raw.value.apc = ffi::TerminalUnknownStringSequence {
        truncated: true,
        content: ffi::String {
            ptr: apc_bytes.as_ptr(),
            len: apc_bytes.len(),
        },
    };
    assert_eq!(
        // SAFETY: `raw` is a live local with the tag and `apc` written,
        // and its content points into `apc_bytes`, which outlives it.
        unsafe { UnknownSequence::from_raw(&raw const raw) },
        Some(UnknownSequence::Apc {
            content: b"Gf=100",
            truncated: true,
        })
    );

    raw.tag = ffi::TerminalUnknownSequenceTag::OSC;
    raw.value.osc = ffi::TerminalUnknownOscSequence {
        truncated: false,
        content: ffi::String {
            ptr: osc_bytes.as_ptr(),
            len: osc_bytes.len(),
        },
        terminator: ffi::OscTerminator::ST,
    };
    assert_eq!(
        // SAFETY: Ditto, with `osc` written and pointing into `osc_bytes`.
        unsafe { UnknownSequence::from_raw(&raw const raw) },
        Some(UnknownSequence::Osc {
            content: b"7400;status=busy",
            truncated: false,
            terminator: osc::Terminator::St,
        })
    );

    // A terminator added upstream later has no Rust value, so the
    // sequence is skipped rather than given an invented one.
    raw.value.osc.terminator = ffi::OscTerminator::BEL + 1;
    // SAFETY: Ditto
    assert_eq!(unsafe { UnknownSequence::from_raw(&raw const raw) }, None);

    // A kind added upstream later has no Rust value either. That the
    // trampoline then skips the closure is checked by the miri mock in
    // `miri_soundness::unknown_sequence_skips_unknown_tags_and_terminators`.
    raw.tag = ffi::TerminalUnknownSequenceTag::OSC + 1;
    // SAFETY: Ditto; an unknown tag makes `from_raw` read nothing else.
    assert_eq!(unsafe { UnknownSequence::from_raw(&raw const raw) }, None);
}
