//! CPU-only terminal screenshot: `cargo run --no-default-features --features render-cpu --example headless`.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::fmt::Write as _;
use terminal_engine::{
    SelectionInput, Session, SessionOptions, Theme,
    headless::{RenderOptions, Renderer},
};

fn main() -> terminal_engine::Result<()> {
    let options = RenderOptions::default();
    let renderer = Renderer::new(options.clone())?;
    let mut session = Session::replay({
        let mut configured: SessionOptions = SessionOptions::default();
        configured.columns = 92;
        configured.rows = 26;
        configured.cell_width = options.cell_width;
        configured.cell_height = options.cell_height;
        configured.shell_integration = false;
        configured
    })?;
    session.set_theme(&Theme {
        foreground: Some(0xd5deef),
        background: Some(0x101827),
        cursor: Some(0x7dd3fc),
        ..Theme::default()
    })?;
    let mut screen = String::from("\x1b[2J\x1b[?25l");
    let mut put = |row: u32, column: u32, text: &str| {
        write!(screen, "\x1b[{row};{column}H{text}\x1b[0m").unwrap();
    };
    put(
        2,
        4,
        "\x1b[1;38;2;125;211;252mTERMINAL ENGINE\x1b[0m  \x1b[38;2;100;116;139m/  CPU RENDERING",
    );
    put(
        3,
        4,
        "\x1b[38;2;51;65;85m──────────────────────────────────────────────────────────────────────────────────────",
    );
    put(
        5,
        4,
        "\x1b[1;38;2;226;232;240mA terminal. No window required.",
    );
    put(
        7,
        4,
        "\x1b[38;2;148;163;184mNative VT state · shaped fonts · portable PNG output",
    );
    put(
        9,
        4,
        "\x1b[38;2;74;222;128m❯\x1b[0m cargo run --features render-cpu --example headless",
    );
    put(
        11,
        6,
        "\x1b[38;2;74;222;128m✓\x1b[0m Session and independent View",
    );
    put(
        12,
        6,
        "\x1b[38;2;74;222;128m✓\x1b[0m True color, bold, \x1b[3mitalic\x1b[23m, \x1b[4munderline\x1b[24m",
    );
    put(
        13,
        6,
        "\x1b[38;2;74;222;128m✓\x1b[0m Unicode: café  e\u{301}  Ελληνικά  日本語",
    );
    put(
        14,
        6,
        "\x1b[38;2;74;222;128m✓\x1b[0m Kitty images, selection, and cursor",
    );
    put(
        16,
        4,
        "\x1b[38;2;51;65;85m──────────────────────────────────────────────────────────────────────────────────────",
    );
    put(
        18,
        4,
        "\x1b[1;38;2;148;163;184mPALETTE\x1b[0m    \x1b[48;2;125;211;252m    \x1b[0m \x1b[48;2;167;139;250m    \x1b[0m \x1b[48;2;74;222;128m    \x1b[0m \x1b[48;2;251;191;36m    \x1b[0m \x1b[48;2;251;113;133m    \x1b[0m",
    );
    put(
        20,
        4,
        "\x1b[38;2;148;163;184mSelection belongs to the observer, not the process.",
    );
    put(
        22,
        4,
        "\x1b[38;2;125;211;252m❯\x1b[0m ready for the next command",
    );
    put(
        25,
        4,
        "\x1b[38;2;100;116;139m92 × 26 cells    16 px type    cosmic-text / CPU    target/headless.png",
    );
    // A small, raw-RGBA Kitty graphic exercises placement and alpha composition.
    let mut pixels = Vec::new();
    for y in 0..88_u32 {
        for x in 0..100_u32 {
            let inside = (12..88).contains(&x) && (10..78).contains(&y);
            let chevron = x.abs_diff(35) + y.abs_diff(44) / 2 < 13;
            let line = (55..79).contains(&x) && (58..63).contains(&y);
            pixels.extend_from_slice(if chevron || line {
                &[16, 24, 39, 255]
            } else if inside {
                &[125, 211, 252, 255]
            } else {
                &[0, 0, 0, 0]
            });
        }
    }
    write!(
        screen,
        "\x1b[5;77H\x1b_Ga=T,f=32,s=100,v=88,c=10,r=4;{}\x1b\\",
        STANDARD.encode(pixels)
    )
    .unwrap();
    screen.push_str("\x1b[22;31H\x1b[6 q\x1b[?25h");
    session.feed(screen.as_bytes())?;
    let mut view = session.view()?;
    view.select(SelectionInput {
        kind: "range".into(),
        column: 3,
        row: 19,
        end_column: Some(50),
        end_row: Some(19),
        rectangle: false,
    })?;
    let screenshot = renderer.render_view(&mut view)?;
    let path = std::env::args_os()
        .nth(1)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "target/headless.png".into());
    if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    screenshot.save_png(&path)?;
    println!(
        "{} ({} × {} pixels)",
        path.display(),
        screenshot.width(),
        screenshot.height()
    );
    Ok(())
}
