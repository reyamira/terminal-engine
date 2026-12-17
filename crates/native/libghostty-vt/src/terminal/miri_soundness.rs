use super::*;

// Miri cannot run Zig. These shims implement only native handle ownership
// and synchronous callback dispatch; the constructor, registration,
// trampolines and destructor under test are the actual Rust wrapper.
struct MockTerminal {
    userdata: *mut std::ffi::c_void,
    write: ffi::TerminalWritePtyFn,
    read: ffi::TerminalClipboardReadFn,
    resize: ffi::TerminalResizeWindowFn,
    unknown: ffi::TerminalUnknownSequenceFn,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ghostty_terminal_new(
    _: *const ffi::Allocator,
    out: *mut ffi::Terminal,
    _: u16,
    _: u16,
) -> ffi::Result::Type {
    let terminal = Box::new(MockTerminal {
        userdata: std::ptr::null_mut(),
        write: None,
        read: None,
        resize: None,
        unknown: None,
    });
    // SAFETY: The constructor supplies a writable out parameter.
    unsafe { *out = Box::into_raw(terminal).cast() };
    ffi::Result::SUCCESS
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ghostty_terminal_free(terminal: ffi::Terminal) {
    // SAFETY: The wrapper frees the handle from new exactly once.
    unsafe { drop(Box::from_raw(terminal.cast::<MockTerminal>())) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ghostty_terminal_set(
    terminal: ffi::Terminal,
    option: ffi::TerminalOption::Type,
    value: *const std::ffi::c_void,
) -> ffi::Result::Type {
    // SAFETY: Registration supplies a live handle with exclusive access.
    let terminal = unsafe { &mut *terminal.cast::<MockTerminal>() };
    match option {
        ffi::TerminalOption::USERDATA => terminal.userdata = value.cast_mut(),
        ffi::TerminalOption::WRITE_PTY => {
            // SAFETY: The wrapper supplies the matching callback ABI.
            terminal.write = Some(unsafe { std::mem::transmute(value) });
        }
        ffi::TerminalOption::CLIPBOARD_READ => {
            // SAFETY: The wrapper supplies the matching callback ABI.
            terminal.read = Some(unsafe { std::mem::transmute(value) });
        }
        ffi::TerminalOption::RESIZE_WINDOW => {
            // SAFETY: The wrapper supplies the matching callback ABI.
            terminal.resize = Some(unsafe { std::mem::transmute(value) });
        }
        ffi::TerminalOption::UNKNOWN_SEQUENCE => {
            // SAFETY: The wrapper supplies the matching callback ABI.
            terminal.unknown = Some(unsafe { std::mem::transmute(value) });
        }
        _ => return ffi::Result::INVALID_VALUE,
    }
    ffi::Result::SUCCESS
}

unsafe extern "C" fn reply_to_read(
    read: *const ffi::ClipboardRead,
    _: *const ffi::ClipboardReadReply,
) {
    // SAFETY: The synchronous request stores the live mock handle in ctx.
    let terminal = unsafe { (*read).ctx.cast_mut().cast::<ffi::TerminalImpl>() };
    // SAFETY: This models a clipboard reply's nested pty write dispatch.
    unsafe { ghostty_terminal_vt_write(terminal, b"reply".as_ptr(), 5) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ghostty_terminal_vt_write(
    terminal: ffi::Terminal,
    data: *const u8,
    len: usize,
) {
    let (userdata, write, read, resize, unknown) = {
        // SAFETY: The wrapper supplies a live handle. End this borrow
        // before dispatch, since a clipboard reply can dispatch again.
        let mock = unsafe { &*terminal.cast::<MockTerminal>() };
        (
            mock.userdata,
            mock.write,
            mock.read,
            mock.resize,
            mock.unknown,
        )
    };
    // SAFETY: vt_write supplies initialized bytes for this call.
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    if let Some(kind) = bytes.strip_prefix(b"resize:") {
        // The libghostty these bindings build against only sends tags
        // they know, so a kind added upstream later can only be faked
        // here. The input picks the tag.
        let known = kind == b"grid";
        // Write only the tag and the active field, leaving the rest of the
        // union (and struct padding) uninitialized, so miri flags any
        // read of bytes upstream never wrote. An unknown kind has no
        // field we know, so its whole union stays uninitialized and miri
        // also flags a grid read before the tag is checked.
        let mut request = MaybeUninit::<ffi::TerminalResizeWindow>::uninit();
        let p = request.as_mut_ptr();
        // SAFETY: `p` points to writable, aligned storage for the struct,
        // and `&raw mut` makes no reference to the uninitialized memory.
        // This matches `lib.TaggedUnion.cval`, whose `@unionInit` leaves
        // the rest of the union undefined.
        unsafe {
            if known {
                (&raw mut (*p).tag).write(ffi::TerminalResizeWindowTag::GRID);
                (&raw mut (*p).value.grid).write(ffi::TerminalResizeWindowGrid {
                    rows: 30,
                    columns: 100,
                });
            } else {
                (&raw mut (*p).tag).write(ffi::TerminalResizeWindowTag::GRID + 1);
            }
        }
        // SAFETY: Registration provided this callback and its userdata;
        // the request remains live throughout synchronous dispatch.
        unsafe { resize.unwrap()(terminal, userdata, p.cast_const()) };
    } else if let Some(kind) = bytes.strip_prefix(b"unknown:") {
        // Like `resize:` above, the input picks the shape and only the tag
        // and the active field are written. `future` is a kind added
        // upstream later, so its whole union stays uninitialized;
        // `osc-badterm` is an OSC with a terminator added upstream later.
        let content = b"payload";
        let content = ffi::String {
            ptr: content.as_ptr(),
            len: content.len(),
        };
        let mut sequence = MaybeUninit::<ffi::TerminalUnknownSequence>::uninit();
        let p = sequence.as_mut_ptr();
        // SAFETY: As for `resize:` above.
        unsafe {
            match kind {
                b"apc" => {
                    (&raw mut (*p).tag).write(ffi::TerminalUnknownSequenceTag::APC);
                    (&raw mut (*p).value.apc).write(ffi::TerminalUnknownStringSequence {
                        truncated: true,
                        content,
                    });
                }
                b"osc" | b"osc-badterm" => {
                    let terminator = if kind == b"osc" {
                        ffi::OscTerminator::BEL
                    } else {
                        ffi::OscTerminator::BEL + 1
                    };
                    (&raw mut (*p).tag).write(ffi::TerminalUnknownSequenceTag::OSC);
                    (&raw mut (*p).value.osc).write(ffi::TerminalUnknownOscSequence {
                        truncated: false,
                        content,
                        terminator,
                    });
                }
                _ => (&raw mut (*p).tag).write(ffi::TerminalUnknownSequenceTag::OSC + 1),
            }
        }
        // SAFETY: Registration provided this callback and its userdata;
        // the sequence and its static content remain live throughout
        // synchronous dispatch.
        unsafe { unknown.unwrap()(terminal, userdata, p.cast_const()) };
    } else if bytes == b"clipboard" {
        let request = ffi::ClipboardRead {
            ctx: terminal.cast(),
            reply: Some(reply_to_read),
            ..ffi::ClipboardRead::default()
        };
        // SAFETY: Registration provided this callback and its userdata;
        // the request remains live throughout synchronous dispatch.
        unsafe { read.unwrap()(terminal, userdata, &raw const request) };
    } else {
        // SAFETY: Registration provided this callback and its userdata.
        unsafe { write.unwrap()(terminal, userdata, data, len) };
    }
}

#[test]
fn moved_terminal_callbacks_and_destruction() {
    use std::cell::Cell;
    struct CountDrop<'a>(&'a Cell<usize>);
    impl Drop for CountDrop<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    fn dispatch<'alloc: 'cb, 'cb>(mut terminal: Terminal<'alloc, 'cb>) -> Terminal<'alloc, 'cb> {
        terminal.vt_write(b"reply");
        terminal
    }

    let drops = Cell::new(0);
    let calls = Cell::new(0);
    let mut terminal = Terminal::new(8, 2).unwrap();
    let first = CountDrop(&drops);
    let observed = &calls;
    terminal
        .on_pty_write(move |_, bytes| {
            let _guard = &first;
            assert_eq!(bytes, b"reply");
            observed.set(observed.get() + 1);
        })
        .unwrap();
    let mut terminal = dispatch(terminal);
    assert_eq!(calls.get(), 1);
    assert_eq!(drops.get(), 0);

    let second = CountDrop(&drops);
    terminal
        .on_pty_write(move |_, bytes| {
            let _guard = &second;
            assert_eq!(bytes, b"reply");
            observed.set(observed.get() + 10);
        })
        .unwrap();
    assert_eq!(drops.get(), 1);
    drop(dispatch(terminal));
    assert_eq!(calls.get(), 11);
    assert_eq!(drops.get(), 2);
    drop(Terminal::new(8, 2).unwrap());
}

#[test]
fn moved_terminal_nested_clipboard_reply() {
    let order = std::cell::RefCell::new(Vec::new());
    let mut terminal = Terminal::new(8, 2).unwrap();
    terminal
        .on_pty_write(|_, bytes| {
            assert_eq!(bytes, b"reply");
            order.borrow_mut().push(2);
        })
        .unwrap();
    terminal
        .on_clipboard_read(|_, request| {
            order.borrow_mut().push(1);
            request.reply(Ok(&[])).finish();
            order.borrow_mut().push(3);
        })
        .unwrap();
    fn dispatch(mut terminal: Terminal<'_, '_>) {
        terminal.vt_write(b"clipboard");
    }
    dispatch(terminal);
    assert_eq!(*order.borrow(), [1, 2, 3]);
}
