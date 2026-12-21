//! Kitty image storage for browser-local terminals. Pixels stay in the native
//! store; the host reads each image once per generation.
use crate::{
    state::{Image, PLACEMENT_WORDS, Result},
    terminal::{Terminal, check, input, out},
};
use libghostty_vt_sys as ffi;
use std::{ffi::c_void, io::Cursor, ptr, sync::Once};

pub fn install_png_decoder() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let decoder: ffi::SysDecodePngFn = Some(decode_png);
        // The option takes the function pointer itself, not its address.
        unsafe {
            ffi::ghostty_sys_set(
                ffi::SysOption::DECODE_PNG,
                decoder.map_or(ptr::null(), |f| f as *const c_void),
            );
        }
    });
}

unsafe extern "C" fn decode_png(
    _userdata: *mut c_void,
    allocator: *const ffi::Allocator,
    data: *const u8,
    len: usize,
    image: *mut ffi::SysImage,
) -> bool {
    let data = unsafe { std::slice::from_raw_parts(data, len) };
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(png::Transformations::ALPHA | png::Transformations::STRIP_16);
    let Ok(mut reader) = decoder.read_info() else {
        return false;
    };
    let (width, height) = reader.info().size();
    let Some(pixels) = (width as usize).checked_mul(height as usize) else {
        return false;
    };
    let Some(bytes) = pixels.checked_mul(4) else {
        return false;
    };
    let channels = match reader.output_color_type() {
        (png::ColorType::Rgba, png::BitDepth::Eight) => 4,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => 2,
        _ => return false,
    };
    if bytes == 0 || reader.output_buffer_size() != Some(pixels * channels) {
        return false;
    }
    // Ghostty's allocator enforces its image cap before untrusted sizes allocate.
    let target = unsafe { ffi::ghostty_alloc(allocator, bytes) };
    if target.is_null() {
        return false;
    }
    let rgba = unsafe {
        ptr::write_bytes(target, 0, bytes);
        std::slice::from_raw_parts_mut(target, bytes)
    };
    if reader.next_frame(&mut rgba[..pixels * channels]).is_err() || reader.finish().is_err() {
        unsafe { ffi::ghostty_free(allocator, target, bytes) };
        return false;
    }
    if channels == 2 {
        for i in (0..pixels).rev() {
            let (luma, alpha) = (rgba[2 * i], rgba[2 * i + 1]);
            rgba[4 * i..4 * i + 4].copy_from_slice(&[luma, luma, luma, alpha]);
        }
    }
    unsafe {
        *image = ffi::SysImage {
            width,
            height,
            data: target,
            data_len: bytes,
        };
    }
    true
}

impl Terminal {
    fn graphics(&self) -> Result<ffi::KittyGraphics> {
        let mut graphics: ffi::KittyGraphics = ptr::null_mut();
        self.get(ffi::TerminalData::KITTY_GRAPHICS, &mut graphics)?;
        Ok(graphics)
    }

    /// Append the placements captured by the last refresh, in paint order.
    pub fn placements(&mut self, words: &mut Vec<u32>) -> Result<()> {
        use ffi::RenderStateImageData as Data;
        const KEYS: [ffi::RenderStateImageData::Type; 14] = [
            Data::IMAGE_ID,
            Data::LAYER,
            Data::Z,
            Data::VIEWPORT_COL,
            Data::VIEWPORT_ROW,
            Data::CELL_OFFSET_X,
            Data::CELL_OFFSET_Y,
            Data::PIXEL_WIDTH,
            Data::PIXEL_HEIGHT,
            Data::SOURCE_X,
            Data::SOURCE_Y,
            Data::SOURCE_WIDTH,
            Data::SOURCE_HEIGHT,
            Data::KITTY_PLACEMENT_ID,
        ];
        words.clear();
        unsafe {
            check(ffi::ghostty_render_state_get(
                self.state,
                ffi::RenderStateData::IMAGE_ITERATOR,
                out(&mut self.images),
            ))?;
            while ffi::ghostty_render_state_image_iterator_next(self.images) {
                let mut generation = 0u64;
                check(ffi::ghostty_render_state_image_get(
                    self.images,
                    Data::IMAGE_GENERATION,
                    out(&mut generation),
                ))?;
                // Every key is a 32-bit value; signed keys keep their bit pattern.
                for key in KEYS {
                    let mut value = 0u32;
                    check(ffi::ghostty_render_state_image_get(
                        self.images,
                        key,
                        out(&mut value),
                    ))?;
                    words.push(value);
                }
                words.extend([generation as u32, (generation >> 32) as u32]);
            }
        }
        let (rows, _) = words.as_chunks_mut::<PLACEMENT_WORDS>();
        rows.sort_by_key(|row| (row[1], row[2] as i32, row[0]));
        Ok(())
    }

    /// The current pixels of a stored image, or `None` after deletion or eviction.
    pub fn with_image<R>(
        &self,
        id: u32,
        read: impl FnOnce(Image<'_>) -> Result<R>,
    ) -> Result<Option<R>> {
        use ffi::KittyGraphicsImageData as Data;
        let graphics = self.graphics()?;
        // The borrow of self keeps the store unchanged while pixels are in use.
        unsafe {
            let image = ffi::ghostty_kitty_graphics_image(graphics, id);
            if image.is_null() {
                return Ok(None);
            }
            let (mut width, mut height, mut generation, mut format) = (0u32, 0u32, 0u64, 0);
            for (key, value) in [
                (Data::WIDTH, out(&mut width)),
                (Data::HEIGHT, out(&mut height)),
                (Data::GENERATION, out(&mut generation)),
                (Data::FORMAT, out(&mut format)),
            ] {
                check(ffi::ghostty_kitty_graphics_image_get(image, key, value))?;
            }
            let mut pixels = ffi::String {
                ptr: ptr::null(),
                len: 0,
            };
            let code = ffi::ghostty_kitty_graphics_image_get(image, Data::PIXELS, out(&mut pixels));
            if code == ffi::Result::NO_VALUE || pixels.ptr.is_null() {
                return Ok(None);
            }
            check(code)?;
            let channels = match format {
                ffi::KittyImageFormat::GRAY => 1,
                ffi::KittyImageFormat::GRAY_ALPHA => 2,
                ffi::KittyImageFormat::RGB => 3,
                ffi::KittyImageFormat::RGBA => 4,
                _ => return Err("unsupported stored image format".into()),
            };
            read(Image {
                width,
                height,
                generation,
                channels,
                pixels: std::slice::from_raw_parts(pixels.ptr, pixels.len),
            })
            .map(Some)
        }
    }

    /// Advance animations on the caller's monotonic clock. Returns the next due time.
    pub fn tick_images(&mut self, now_ms: u64) -> Result<Option<u64>> {
        let graphics = self.graphics()?;
        let mut next = 0;
        let code =
            unsafe { ffi::ghostty_kitty_graphics_animation_tick(graphics, now_ms, &mut next) };
        if code == ffi::Result::NO_VALUE {
            return Ok(None);
        }
        check(code)?;
        Ok(Some(next))
    }

    pub(crate) fn configure_images(&mut self, limit: u64) -> Result<()> {
        if limit != 0 {
            install_png_decoder();
            // A whole image can arrive as one base64 command.
            let command = usize::try_from(limit).map_err(|e| e.to_string())? / 3 * 4 + 4096;
            self.set(ffi::TerminalOption::APC_MAX_BYTES_KITTY, input(&command))?;
        }
        self.set(
            ffi::TerminalOption::KITTY_IMAGE_STORAGE_LIMIT,
            input(&limit),
        )
    }
}
