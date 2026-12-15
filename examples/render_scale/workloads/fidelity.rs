use super::replay;
use crate::{Result, ViewRenderer};
use base64::{Engine, engine::general_purpose::STANDARD};
use terminal_engine::{Session, View};

fn observe(renderer: &mut impl ViewRenderer, view: &mut View) -> Result<Vec<u8>> {
    renderer.draw_view(view)?;
    renderer.read()
}

fn expect(pixels: &[u8], x: usize, y: usize, expected: [u8; 3], label: &str) -> Result<()> {
    let start = (y * 800 + x) * 4;
    let actual = &pixels[start..start + 4];
    if actual[3] != 255 || actual.iter().zip(expected).any(|(a, b)| a.abs_diff(b) > 2) {
        return Err(format!("{label} at {x},{y}: expected {expected:?}, got {actual:?}").into());
    }
    Ok(())
}

fn place(session: &mut Session, args: &str, data: &[u8]) -> Result<()> {
    session.feed(
        format!(
            "\x1b[4;3H\x1b_Ga=T,q=2,C=1,{args};{}\x1b\\",
            STANDARD.encode(data)
        )
        .as_bytes(),
    )?;
    Ok(())
}

pub fn fidelity(mut renderer: impl ViewRenderer) -> Result<()> {
    let mut session = replay(80, 24)?;
    session.feed(
        "\x1b[?25l\x1b[38;2;255;255;255m████\x1b[0m\x1b[4;3H\x1b[48;2;11;19;37m  \x1b[0m"
            .as_bytes(),
    )?;
    session.feed("\x1b[5;5H\x1b[38;2;255;255;255m▒\x1b[0m".as_bytes())?;
    let mut view = session.view()?;
    let original = observe(&mut renderer, &mut view)?;
    for y in 0..22 {
        for x in 0..40 {
            expect(&original, x, y, [255; 3], "block seam")?;
        }
    }
    // The lowest Kitty layer cannot cover an explicit cell background.
    place(
        &mut session,
        "i=3,s=1,v=1,c=4,r=2,z=-1073741825,f=24",
        &[240, 0, 0],
    )?;
    let low = observe(&mut renderer, &mut view)?;
    expect(&low, 25, 76, [11, 19, 37], "cell background")?;
    expect(&low, 55, 76, [240, 0, 0], "lower RGB image")?;
    // The blue crop starts halfway between texel centers. Native bilinear
    // filtering clamps to the texture, not the crop, so red contributes at left.
    place(
        &mut session,
        "i=4,s=2,v=1,x=1,y=0,w=1,h=1,c=4,r=2,z=-1,f=32",
        &[255, 0, 0, 255, 0, 0, 220, 255],
    )?;
    let under = observe(&mut renderer, &mut view)?;
    expect(&under, 25, 76, [162, 0, 180], "filtered crop edge")?;
    expect(&under, 55, 76, [0, 0, 220], "scaled crop")?;
    // Correct glyph coverage against the cell, then blend over blue in linear light.
    expect(&under, 45, 99, [138, 138, 230], "shade over image")?;
    place(
        &mut session,
        "i=5,s=1,v=1,c=3,r=1,z=1,f=32",
        &[0, 200, 0, 128],
    )?;
    let over = observe(&mut renderer, &mut view)?;
    expect(
        &over,
        45,
        76,
        [0, 147, 161],
        "linear-light transparent overlay",
    )?;
    expect(&over, 55, 76, [0, 0, 220], "overlay bounds")?;
    // Explicit frame selection uses the same native storage as timed playback,
    // without scheduling a race between the system clock and GPU readback.
    session
        .feed(b"\x1b_Ga=f,f=32,i=5,s=1,v=1,z=60,q=2;/8AA/w==\x1b\\\x1b_Ga=a,i=5,c=2,q=2\x1b\\")?;
    let second = observe(&mut renderer, &mut view)?;
    expect(&second, 25, 76, [255, 192, 0], "animation frame 2")?;
    session.feed(b"\x1b_Ga=d,d=A,q=2\x1b\\")?;
    if observe(&mut renderer, &mut view)? != original {
        return Err("stale layer after deleting Kitty images".into());
    }
    // Halfway between black and white in linear light is about 188 in sRGB.
    place(
        &mut session,
        "i=6,s=2,v=1,c=4,r=1,f=24",
        &[0, 0, 0, 255, 255, 255],
    )?;
    let gradient = observe(&mut renderer, &mut view)?;
    expect(&gradient, 39, 76, [183; 3], "linear-light interpolation")?;
    expect(&gradient, 59, 76, [255; 3], "clamped image edge")?;
    println!(
        "passed: block seams, RGB, background order, crop, scale, alpha, shaded text, filtering, animation, deletion"
    );
    Ok(())
}
