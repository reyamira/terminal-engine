use super::*;
use crate::{ScrollNavigation, SessionOptions};

fn session(columns: u32, rows: u32) -> Session {
    Session::replay(SessionOptions {
        columns,
        rows,
        cell_width: 1,
        cell_height: 1,
        ..SessionOptions::default()
    })
    .unwrap()
}

fn find(text: &str, target: &str) -> Recognition {
    recognize_text(text)
        .into_iter()
        .find(|found| found.target == target)
        .unwrap_or_else(|| panic!("reference {target:?} missing in {text:?}"))
}

#[test]
fn text_references_preserve_utf8_offsets_and_locations() {
    let text = "界 src/模块.rs:12:7 ./build/output /var/log/app.log ~/notes.txt C:\\src\\main.cpp(9, 2) Makefile:4";
    let source = find(text, "src/模块.rs");
    assert_eq!(source.kind, RecognitionKind::FilePath);
    assert_eq!((source.line, source.column), (Some(12), Some(7)));
    assert_eq!(&text[source.range], "src/模块.rs:12:7");
    for path in ["./build/output", "/var/log/app.log", "~/notes.txt"] {
        assert_eq!(find(text, path).kind, RecognitionKind::FilePath);
    }
    let windows = find(text, "C:\\src\\main.cpp");
    assert_eq!((windows.line, windows.column), (Some(9), Some(2)));
    assert_eq!(find(text, "Makefile").line, Some(4));
    let quoted = find("\"/tmp/my project/file.rs\":8:3", "/tmp/my project/file.rs");
    assert_eq!((quoted.line, quoted.column), (Some(8), Some(3)));
}

#[test]
fn diagnostics_and_stack_frames_have_navigable_targets() {
    for (text, path, kind, line, column) in [
        (
            "src/lib.rs:10:4: error: wrong type",
            "src/lib.rs",
            RecognitionKind::CompilerDiagnostic,
            10,
            Some(4),
        ),
        (
            "  --> src/lib.rs:2:9",
            "src/lib.rs",
            RecognitionKind::CompilerDiagnostic,
            2,
            Some(9),
        ),
        (
            "    at start (/tmp/index.js:20:5)",
            "/tmp/index.js",
            RecognitionKind::StackTrace,
            20,
            Some(5),
        ),
        (
            "\tat example.Main.run(Main.java:42)",
            "Main.java",
            RecognitionKind::StackTrace,
            42,
            None,
        ),
        (
            "  File \"/tmp/my project/app.py\", line 18, in start",
            "/tmp/my project/app.py",
            RecognitionKind::StackTrace,
            18,
            None,
        ),
        (
            "   at App.Run() in C:\\work dir\\App.cs:line 23",
            "C:\\work dir\\App.cs",
            RecognitionKind::StackTrace,
            23,
            None,
        ),
        (
            "lib/app.rb:6:in `run'",
            "lib/app.rb",
            RecognitionKind::StackTrace,
            6,
            None,
        ),
    ] {
        let found = find(text, path);
        assert_eq!(found.kind, kind, "{text}");
        assert_eq!((found.line, found.column), (Some(line), column), "{text}");
    }
}

#[test]
fn urls_take_priority_and_keep_balanced_punctuation() {
    let text = "See (https://example.org/界_(x)), www.example.org/test. main.rs:3";
    let url = find(text, "https://example.org/界_(x)");
    assert_eq!(url.kind, RecognitionKind::Url);
    assert_eq!(&text[url.range], "https://example.org/界_(x)");
    assert_eq!(
        find(text, "www.example.org/test").kind,
        RecognitionKind::Url
    );
    assert_eq!(find(text, "main.rs").kind, RecognitionKind::FilePath);
    let matches = recognize_text(text);
    assert!(
        matches
            .windows(2)
            .all(|pair| pair[0].range.end <= pair[1].range.start)
    );
}

#[test]
fn ip_addresses_validate_octets_ports_and_boundaries() {
    let text = "127.0.0.1:8080 [2001:db8::1]:443 ::1 192.0.2.5.";
    for (ip, port) in [
        ("127.0.0.1", Some(8080)),
        ("2001:db8::1", Some(443)),
        ("::1", None),
        ("192.0.2.5", None),
    ] {
        let found = find(text, ip);
        assert_eq!(found.kind, RecognitionKind::IpAddress);
        assert_eq!(found.port, port);
    }
    for invalid in [
        "999.0.0.1",
        "127.0.0.1:65536",
        "[::1]:70000",
        "a127.0.0.1z",
        "127.0.0.1.2",
    ] {
        assert!(
            !recognize_text(invalid)
                .iter()
                .any(|found| found.kind == RecognitionKind::IpAddress),
            "{invalid}"
        );
    }
}

#[test]
fn commit_hashes_do_not_match_inside_larger_identifiers() {
    let text = "commit deadbeef; #abcdef1 commit 1234567 count 7654321 notadeadbeefz";
    for hash in ["deadbeef", "abcdef1", "1234567"] {
        assert_eq!(find(text, hash).kind, RecognitionKind::GitCommit);
    }
    let hashes: Vec<_> = recognize_text(text)
        .into_iter()
        .filter(|found| found.kind == RecognitionKind::GitCommit)
        .map(|found| found.target)
        .collect();
    assert_eq!(hashes, ["deadbeef", "abcdef1", "1234567"]);
}

#[test]
fn unicode_wrapped_urls_map_back_to_viewport_cells() {
    let mut owner = session(12, 4);
    let url = "https://example.org/🦀/e\u{301}";
    owner.feed(format!("界 {url}").as_bytes()).unwrap();
    let revision = owner.revision();
    let detected = owner.detect_at(5, 1).unwrap().unwrap();
    assert_eq!(detected.recognition.kind, RecognitionKind::Url);
    assert_eq!(detected.recognition.target, url);
    assert_eq!(detected.text, url);
    assert_eq!(
        detected.spans[0],
        RecognitionSpan {
            row: 0,
            column: 3,
            end_column: 12
        }
    );
    assert!(detected.spans.len() >= 2);
    let mut observer = owner.view().unwrap();
    assert_eq!(observer.detect_at(5, 1).unwrap(), Some(detected));
    assert_eq!(owner.revision(), revision);
    assert!(owner.detect_at(0, 0).unwrap().is_none());
    assert!(owner.detect_at(12, 0).is_err());
    assert!(observer.detect_at(0, 4).is_err());
}

#[test]
fn native_links_override_label_recognition_and_include_wide_tails() {
    let mut owner = session(40, 2);
    owner
        .feed("\x1b]8;;custom:untrusted\x1b\\界e\u{301} main.rs:4\x1b]8;;\x1b\\".as_bytes())
        .unwrap();
    let mut observer = owner.view().unwrap();
    let found = owner.detect_at(1, 0).unwrap().unwrap();
    assert_eq!(found.recognition.kind, RecognitionKind::NativeLink);
    assert_eq!(found.recognition.target, "custom:untrusted");
    assert_eq!(found.text, "界e\u{301} main.rs:4");
    assert_eq!(
        found.spans,
        [RecognitionSpan {
            row: 0,
            column: 0,
            end_column: 13
        }]
    );
    assert_eq!(owner.detect_at(2, 0).unwrap(), Some(found.clone()));
    assert_eq!(observer.detect_at(1, 0).unwrap(), Some(found));
    assert_eq!(
        observer.hyperlink(0, 0).unwrap().as_deref(),
        Some("custom:untrusted")
    );
}

#[test]
fn observer_recognition_uses_its_own_scroll_position() {
    let mut owner = session(30, 2);
    owner
        .feed(b"first.rs:3\r\nsecond.rs:7\r\nthird.rs:8")
        .unwrap();
    let mut observer = owner.view().unwrap();
    observer.scroll(ScrollNavigation::Top).unwrap();
    let owner_reference = owner.detect_at(0, 0).unwrap().unwrap();
    let observer_reference = observer.detect_at(0, 0).unwrap().unwrap();
    assert_eq!(owner_reference.recognition.target, "second.rs");
    assert_eq!(observer_reference.recognition.target, "first.rs");
}

#[test]
fn wrapped_references_include_text_above_and_below_the_viewport() {
    let mut owner = session(8, 2);
    let url = "https://example.org/界/long/path";
    owner.feed(url.as_bytes()).unwrap();
    let bottom = owner.detect_at(0, 0).unwrap().unwrap();
    assert_eq!(bottom.recognition.target, url);
    assert_eq!(bottom.text, url);
    assert_eq!(bottom.spans.len(), 2);
    let mut observer = owner.view().unwrap();
    observer.scroll(ScrollNavigation::Top).unwrap();
    let top = observer.detect_at(1, 0).unwrap().unwrap();
    assert_eq!(top.recognition.target, url);
    assert_eq!(top.text, url);
    assert_eq!(top.spans.len(), 2);
    assert_eq!(owner.detect_at(0, 0).unwrap(), Some(bottom));
}

#[test]
fn unbroken_history_cannot_force_unbounded_lookback() {
    let mut owner = session(8, 2);
    owner
        .feed(format!("https://example.org/{}", "a".repeat(8 * 300)).as_bytes())
        .unwrap();
    assert_eq!(
        owner.detect_at(0, 0).unwrap_err().to_string(),
        "logical line exceeds recognition row limit"
    );
}
