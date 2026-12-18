//! The same captured grids drive every backend. Never time VT parsing as painting.
use std::{fmt::Write, time::Instant};
use terminal_engine::{SelectionInput, Session, SessionOptions, Theme, View, headless};

#[cfg(feature = "render-gpu")]
mod gpu;
mod workloads;

pub type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;
const WIDTH: u32 = 800;
const HEIGHT: u32 = 528;

const KITTY: [u8; 16] = [
    255, 64, 64, 255, 64, 255, 64, 255, 64, 64, 255, 255, 255, 255, 64, 255,
];

trait ViewRenderer {
    fn cell_size(&self) -> (u32, u32);
    fn draw_view(&mut self, view: &mut View) -> Result<()>;
    fn read(&mut self) -> Result<Vec<u8>>;
}

impl ViewRenderer for headless::Target {
    fn cell_size(&self) -> (u32, u32) {
        (10, 22)
    }
    fn draw_view(&mut self, view: &mut View) -> Result<()> {
        self.render_view(view)?;
        Ok(())
    }
    fn read(&mut self) -> Result<Vec<u8>> {
        Ok(self
            .screenshot()
            .ok_or("draw before readback")?
            .rgba()
            .to_vec())
    }
}

fn fixture((cell_width, cell_height): (u32, u32)) -> Result<(Session, View)> {
    let mut session = Session::replay({
        let mut options: SessionOptions = Default::default();
        options.columns = 80;
        options.rows = 24;
        options.cell_width = cell_width;
        options.cell_height = cell_height;
        options.shell_integration = false;
        options
    })?;
    session.set_theme(&Theme {
        foreground: Some(0xd5deef),
        background: Some(0x101827),
        cursor: Some(0x7dd3fc),
        ..Default::default()
    })?;
    let mut screen = String::from(
        "\x1b[2J\x1b[2;4H\x1b[1;38;2;125;211;252mTERMINAL ENGINE\x1b[0m     /     OFFSCREEN RENDERING\x1b[3;4H",
    );
    screen.push_str(&"─".repeat(73));
    screen.push_str("\x1b[5;4HASCII  0123456789  ->  !=  =>   \x1b[1mbold\x1b[0m   \x1b[3mitalic\x1b[0m   \x1b[4munderline\x1b[0m");
    screen.push_str(
        "\x1b[7;4Hcafé  e\u{301}   Ελληνικά   日本語   한글   🦀   \u{e0b0}   \u{f120}   end",
    );
    screen.push_str(
        "\x1b[8;4H\x1b[4:2mdouble\x1b[0m   \x1b[4:3mcurly\x1b[0m   \x1b[4:4mdotted\x1b[0m   \x1b[4:5mdashed\x1b[0m   ffi != =>   سلام",
    );
    screen.push_str("\x1b[9;4H┌─────────────────────────────┐  \x1b[48;2;125;211;252m      \x1b[48;2;167;139;250m      \x1b[48;2;74;222;128m      \x1b[48;2;251;191;36m      \x1b[0m\x1b[10;4H│ terminal view  /  80 × 24   │\x1b[11;4H└─────────────────────────────┘");
    screen.push_str("\x1b[13;4HSelection belongs to this view only.");
    for row in 15..=20 {
        write!(
            screen,
            "\x1b[{row};4H\x1b[38;2;74;222;128mok\x1b[0m   session {row:02}   │   \x1b[38;2;167;139;250m{}\x1b[0m",
            "█".repeat(row * 2)
        )?;
    }
    screen.push_str("\x1b[23;4H$ ready \x1b[2 q");
    session.feed(screen.as_bytes())?;
    let mut view = session.view()?;
    view.select(SelectionInput {
        kind: "range".into(),
        column: 3,
        row: 12,
        end_column: Some(37),
        end_row: Some(12),
        rectangle: false,
    })?;
    Ok((session, view))
}

fn elapsed(start: Instant) -> u128 {
    start.elapsed().as_micros()
}
fn median(samples: &mut [u128]) -> u128 {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn memory(label: &str) {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status
            .lines()
            .filter(|l| l.starts_with("VmRSS:") || l.starts_with("Threads:"))
        {
            println!("{label} {line}");
        }
    }
    // One DRM client can have several duplicated fds. These driver counters
    // are separate from process RSS; never add them to host memory.
    let Ok(entries) = std::fs::read_dir("/proc/self/fdinfo") else {
        return;
    };
    let mut clients = std::collections::HashSet::new();
    for entry in entries.flatten() {
        let Ok(info) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let field = |key| {
            info.lines()
                .find_map(|line| line.strip_prefix(key))
                .map(str::trim)
        };
        let (Some(device), Some(id)) = (field("drm-pdev:"), field("drm-client-id:")) else {
            continue;
        };
        if clients.insert((device.to_owned(), id.to_owned())) {
            for key in ["drm-memory-vram:", "drm-resident-vram:", "drm-memory-gtt:"] {
                if let Some(value) = field(key) {
                    println!("{label} {device} client={id} {key} {value}");
                }
            }
        }
    }
}

fn main() -> Result<()> {
    let (gpu, output) = arguments()?;
    let options = {
        let mut options: headless::RenderOptions = Default::default();
        options.padding = 0;
        options.font_family = "FantasqueSansM Nerd Font Mono".into();
        options
    };
    if gpu {
        #[cfg(feature = "render-gpu")]
        return gpu::run(output, options);
        #[cfg(not(feature = "render-gpu"))]
        return Err("enable render-gpu for GPU measurements".into());
    }
    let mut renderer = None;
    run(false, output, move |_, _| {
        if renderer.is_none() {
            renderer = Some(headless::Renderer::new(options.clone())?);
        }
        Ok(renderer.as_ref().unwrap().target())
    })
}

fn run<R: ViewRenderer>(
    gpu: bool,
    output: String,
    mut make: impl FnMut(u32, u32) -> Result<R>,
) -> Result<()> {
    if output == "scale" {
        return workloads::scale(make);
    }
    if output == "fidelity" {
        return workloads::fidelity(make(WIDTH, HEIGHT)?);
    }
    benchmark(gpu, output, || make(WIDTH, HEIGHT))
}

fn arguments() -> Result<(bool, String)> {
    let mut args = std::env::args().skip(1);
    let gpu = match args.next().as_deref() {
        Some("gpu") => true,
        Some("cpu") => false,
        _ => return Err("expected cpu|gpu followed by scale, fidelity or output.png".into()),
    };
    let output = args.next().ok_or("missing output path")?;
    Ok((gpu, output))
}

fn benchmark<R: ViewRenderer>(
    gpu: bool,
    output: String,
    mut make: impl FnMut() -> Result<R>,
) -> Result<()> {
    let start = Instant::now();
    let mut renderer = make()?;
    let init = elapsed(start);
    let (cw, ch) = renderer.cell_size();
    println!("gpu={gpu} cell={cw}x{ch}");
    let (mut session, mut view) = fixture((cw, ch))?;
    let start = Instant::now();
    renderer.draw_view(&mut view)?;
    let first_draw = elapsed(start);
    let pixels = renderer.read()?;
    let first = elapsed(start);
    let bitmap = tiny_skia::Pixmap::from_vec(
        pixels,
        tiny_skia::IntSize::from_wh(cw * 80, ch * 24).unwrap(),
    )
    .ok_or("unexpected RGBA size")?;
    if bitmap.pixels().iter().any(|p| p.alpha() != 255) {
        return Err("expected opaque RGBA pixels".into());
    }
    let start = Instant::now();
    let png = bitmap.encode_png()?;
    let encode = elapsed(start);
    std::fs::write(output, png)?;
    println!("us init={init} first_draw={first_draw} first_with_readback={first} png={encode}");
    for workload in ["unchanged", "one_row", "full_grid"] {
        let mut draws = [0; 9];
        let mut copies = [0; 9];
        let mut totals = [0; 9];
        let mut previous = None;
        for i in 0..draws.len() {
            let changes = match workload {
                "one_row" => format!("\x1b[22;4Hrevision {i:02}\x1b[23;12H"),
                "full_grid" => format!(
                    "\x1b[H{}",
                    char::from(b'a' + i as u8).to_string().repeat(80 * 24)
                ),
                _ => String::new(),
            };
            if !changes.is_empty() {
                session.feed(changes.as_bytes())?;
            }
            let start = Instant::now();
            renderer.draw_view(&mut view)?;
            draws[i] = elapsed(start);
            let copy = Instant::now();
            let rgba = renderer.read()?;
            copies[i] = elapsed(copy);
            totals[i] = elapsed(start);
            let prior = previous.as_deref().unwrap_or_else(|| bitmap.data());
            if (rgba.as_slice() == prior) != changes.is_empty() {
                return Err(
                    format!("{workload}: unexpected pixel change state on draw {i}").into(),
                );
            }
            previous = Some(rgba);
        }
        println!(
            "{workload} median_us draw_or_submit={} copy_or_wait={} total={}",
            median(&mut draws),
            median(&mut copies),
            median(&mut totals)
        );
    }
    use base64::{Engine, engine::general_purpose::STANDARD};
    let command = format!(
        "\x1b[2J\x1b[16;64H\x1b_Ga=T,f=32,s=2,v=2,c=10,r=4,z=1;{}\x1b\\\x1b[23;12H",
        STANDARD.encode(KITTY)
    );
    session.feed(command.as_bytes())?;
    if view.frame()?.placements.len() != 1 {
        return Err("missing native Kitty placement".into());
    }
    let start = Instant::now();
    renderer.draw_view(&mut view)?;
    let pixels = renderer.read()?;
    println!("image_us={}", elapsed(start));
    for (i, (column, row)) in [(64, 15), (71, 15), (64, 18), (71, 18)]
        .into_iter()
        .enumerate()
    {
        let offset = 4 * ((row * ch + ch / 2) * 80 * cw + column * cw + cw / 2) as usize;
        let sample = &pixels[offset..offset + 4];
        if sample
            .iter()
            .zip(&KITTY[4 * i..])
            .any(|(a, b)| a.abs_diff(*b) > 16)
        {
            return Err(format!("incorrect Kitty quadrant {i}: {sample:?}").into());
        }
    }
    memory("single");
    let mut peers = Vec::new();
    for _ in 0..3 {
        let mut peer = make()?;
        let (session, mut view) = fixture((cw, ch))?;
        peer.draw_view(&mut view)?;
        if peer.read()?.as_slice() != bitmap.data() {
            return Err("independent renderers disagree".into());
        }
        peers.push((session, view, peer));
    }
    memory("four");
    std::hint::black_box(peers);
    Ok(())
}
