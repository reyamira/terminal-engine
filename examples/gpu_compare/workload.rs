use super::{COLUMNS, ROWS, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::fmt::Write;

pub(super) fn fixture() -> String {
    let mut text = String::from("\x1b_Ga=d,d=A,q=2\x1b\\\x1b[0m\x1b[r\x1b[2J\x1b[H\x1b[?25l");
    for row in 2..ROWS {
        let _ = write!(
            text,
            "\x1b[{row};3Hrow {row:02}  ASCII 0123456789  |  stable terminal content"
        );
    }
    text.push_str("\x1b[3;3H\x1b[1mBOLD\x1b[0m  \x1b[3mitalic\x1b[0m  \x1b[4munderline\x1b[0m  \x1b[9mstrike\x1b[0m\x1b[K");
    text.push_str("\x1b[5;3Hcafé e\u{301}  Ελληνικά  日本語  한글  🦀  سلام\x1b[K");
    text.push_str("\x1b[7;3HBox: ┌────────┐  blocks: ░▒▓█  braille: ⠁⠂⠄⡀⣿\x1b[K");
    text.push_str("\x1b[8;3H     │  ffi   │  arrows: ←↑→↓  math: ≤ ≥ ≠ ∑\x1b[K");
    text.push_str("\x1b[9;3H     └────────┘  \x1b[38;2;74;222;128mtruecolor\x1b[0m  \x1b[44;97m background \x1b[0m\x1b[K");
    text.push_str("\x1b[11;3H\x1b[4:2mdouble\x1b[0m  \x1b[4:3mcurly\x1b[0m  \x1b[4:4mdotted\x1b[0m  \x1b[4:5mdashed\x1b[0m\x1b[K");
    let pixels = [
        255, 64, 64, 255, 64, 255, 64, 255, 64, 64, 255, 255, 255, 255, 64, 255,
    ];
    let _ = write!(
        text,
        "\x1b[16;60H\x1b_Ga=T,q=2,C=1,f=32,s=2,v=2,c=8,r=4,z=1;{}\x1b\\",
        STANDARD.encode(pixels)
    );
    text.push_str("\x1b[24;3Hready; cursor hidden\x1b[0m");
    text
}

pub(super) fn update(case: &str, index: usize) -> Result<(String, [u8; 3])> {
    let mut text = match case {
        "sparse" => format!("\x1b[13;12H{:04}", index),
        "scroll" => format!("\x1b[24;1H\r\nscroll frame {index:04}  café 日本語\x1b[K"),
        "full_repaint" => {
            let mut text = String::from("\x1b[H");
            for row in 1..=ROWS {
                let ch = char::from(b'a' + ((index + row as usize) % 26) as u8);
                let _ = write!(
                    text,
                    "\x1b[{row};1H\x1b[38;2;{};{};{}m{}",
                    80 + index % 160,
                    80 + row * 4,
                    180,
                    ch.to_string().repeat(COLUMNS as usize)
                );
            }
            text.push_str("\x1b[0m");
            text
        }
        "unicode_graphics" => {
            let mut text = fixture();
            let _ = write!(
                text,
                "\x1b[13;3HUnicode + Kitty frame {index:04}: 🦀 e\u{301} 界"
            );
            text
        }
        _ => return Err("unknown workload".into()),
    };
    // A unique opaque color proves that every input reached the completed frame.
    // Its top-left position also detects incorrect origin or RGBA/BGRA handling.
    let marker = [32 + (index % 192) as u8, 91, 219];
    write!(
        text,
        "\x1b[1;1H\x1b[48;2;{};{};{}m \x1b[0m\x1b[24;1H",
        marker[0], marker[1], marker[2]
    )?;
    Ok((text, marker))
}

pub(super) fn check_marker(
    rgba: &[u8],
    width: u32,
    cell: (u32, u32),
    marker: [u8; 3],
) -> Result<()> {
    let offset = (((cell.1 / 2) * width + cell.0 / 2) * 4) as usize;
    let pixel = rgba.get(offset..offset + 4).ok_or("short frame readback")?;
    if pixel[3] != 255
        || pixel[..3]
            .iter()
            .zip(marker)
            .any(|(a, b)| a.abs_diff(b) > 1)
    {
        return Err(format!(
            "stale frame or incorrect pixel origin/channels: expected {marker:?}, got {pixel:?}"
        )
        .into());
    }
    Ok(())
}
