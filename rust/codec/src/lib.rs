//! Squeeze codec + geometry engine.
//!
//! Pure codec logic: input sniffing/decoding, geometry planning, high-quality
//! resizing, lossy/lossless encoding for JPEG / WebP / AVIF / JPEG XL / PNG,
//! fallback-to-original handling and preview decoding. No UI code lives here,
//! so it can be unit-tested on its own (`cargo test -p squeeze-codec`).

use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Cursor;
use std::sync::Arc;

use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::replace;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageReader, RgbaImage};

pub const MAX_OUTPUT_SIDE: u32 = 16384;
pub const MAX_OUTPUT_PIXELS: u64 = 80_000_000;
pub const MAX_INPUT_DIM: u32 = 16000;

/* ───────────────────────────── formats & modes ───────────────────────────── */

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Lossy,
    Lossless,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Lossy => "lossy",
            Mode::Lossless => "lossless",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Auto,
    WebP,
    Avif,
    Jxl,
    Png,
    Jpeg,
}

impl Format {
    pub const ALL: [Format; 6] = [
        Format::Auto,
        Format::WebP,
        Format::Avif,
        Format::Jxl,
        Format::Png,
        Format::Jpeg,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Format::Auto => "Auto",
            Format::WebP => "WebP",
            Format::Avif => "AVIF",
            Format::Jxl => "JPEG XL",
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
        }
    }

    pub fn tile(self) -> &'static str {
        match self {
            Format::Auto => "AUTO",
            Format::WebP => "WEBP",
            Format::Avif => "AVIF",
            Format::Jxl => "JXL",
            Format::Png => "PNG",
            Format::Jpeg => "JPG",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Format::Auto => "→ WebP, best default",
            Format::WebP => "Modern default",
            Format::Avif => "Smallest photos",
            Format::Jxl => "Newest & high fidelity",
            Format::Png => "Lossless graphics",
            Format::Jpeg => "Legacy universal",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Format::Auto | Format::WebP => "webp",
            Format::Avif => "avif",
            Format::Jxl => "jxl",
            Format::Png => "png",
            Format::Jpeg => "jpg",
        }
    }

    pub fn supports_mode(self, mode: Mode) -> bool {
        match self {
            Format::Png => mode == Mode::Lossless,
            Format::Jpeg => mode == Mode::Lossy,
            Format::Auto | Format::WebP | Format::Avif | Format::Jxl => true,
        }
    }

    pub fn needs_alpha_warning_for(self, mode: Mode) -> bool {
        self == Format::Jpeg
            || (self == Format::Auto && mode == Mode::Lossy && false)
    }

    pub fn guide(self) -> &'static str {
        match self {
            Format::Auto => "Auto resolves to WebP — alpha-safe, broadly supported and a strong size/quality balance.",
            Format::WebP => "Chrome 32+, Edge 18+, Firefox 65+, Safari 14+. Great all-round compression with alpha in both modes. Auto uses WebP.",
            Format::Avif => "Chrome 85+, Edge 121+, Firefox 93+, Safari 16.4+. Usually the smallest lossy photos. Native libavif/libaom encode; lossless AVIF is big.",
            Format::Jxl => "Chrome 155+, Firefox 158+, Safari 17+ (still images) can display JXL; Edge cannot yet. Excellent lossless and high-fidelity compression.",
            Format::Png => "Universal. Lossless only, with alpha. Usually best for screenshots, flat graphics and sharp text.",
            Format::Jpeg => "Universal, but no alpha and older compression. JPEG has no transparency: alpha images are flattened onto the matte colour.",
        }
    }

    pub fn mode_formats(mode: Mode) -> &'static [Format] {
        match mode {
            Mode::Lossy => &[Format::WebP, Format::Avif, Format::Jxl, Format::Jpeg],
            Mode::Lossless => &[Format::WebP, Format::Png, Format::Avif, Format::Jxl],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitMode {
    Crop,
    Contain,
    Skew,
}

impl FitMode {
    pub fn label(self) -> &'static str {
        match self {
            FitMode::Crop => "Crop",
            FitMode::Contain => "Contain",
            FitMode::Skew => "Skew",
        }
    }
    pub fn blurb(self) -> &'static str {
        match self {
            FitMode::Crop => "Fill the box, trim overflow",
            FitMode::Contain => "Fit inside, pad to box",
            FitMode::Skew => "Stretch X/Y to fill box",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            FitMode::Crop => "Crop scales each image to fill the whole box, then trims overflow evenly from the centre. Output is exactly the box size (unless “Don’t enlarge” caps it).",
            FitMode::Contain => "Contain fits the whole image inside the box and centres it. Output is exactly the box size; padding is transparent (or the matte colour for JPEG).",
            FitMode::Skew => "Skew ignores the aspect ratio and stretches width and height independently to force the exact box. Nothing is cropped or padded.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeMode {
    Original,
    Percent,
    Dimensions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JpegSubsample {
    Auto,
    Color444,
    Color420,
}

impl JpegSubsample {
    pub fn label(self) -> &'static str {
        match self {
            JpegSubsample::Auto => "Auto (recommended)",
            JpegSubsample::Color444 => "4:4:4 · best colour",
            JpegSubsample::Color420 => "4:2:0 · smallest",
        }
    }
    pub fn config_label(self) -> &'static str {
        match self {
            JpegSubsample::Auto => "auto chroma",
            JpegSubsample::Color444 => "4:4:4",
            JpegSubsample::Color420 => "4:2:0",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvifSubsample {
    Yuv420,
    Yuv422,
    Yuv444,
}

impl AvifSubsample {
    pub fn label(self) -> &'static str {
        match self {
            AvifSubsample::Yuv420 => "4:2:0 · smallest",
            AvifSubsample::Yuv422 => "4:2:2 · balanced",
            AvifSubsample::Yuv444 => "4:4:4 · best text & colour",
        }
    }
    pub fn config_label(self) -> &'static str {
        match self {
            AvifSubsample::Yuv420 => "4:2:0",
            AvifSubsample::Yuv422 => "4:2:2",
            AvifSubsample::Yuv444 => "4:4:4",
        }
    }
    fn code(self) -> c_int {
        match self {
            AvifSubsample::Yuv420 => 0,
            AvifSubsample::Yuv422 => 1,
            AvifSubsample::Yuv444 => 2,
        }
    }
}

/// The full recipe. Cloneable so background workers get a stable snapshot.
#[derive(Clone, Debug)]
pub struct Settings {
    pub mode: Mode,
    pub format: Format,
    pub matte: [u8; 3],
    pub keep_original: bool,

    pub resize_mode: ResizeMode,
    pub percent: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fit: FitMode,
    pub no_enlarge: bool,

    pub jpeg_quality: u8,
    pub jpeg_subsample: JpegSubsample,
    pub jpeg_progressive: bool,

    pub webp_quality: u8,
    pub webp_method: u8,
    pub webp_alpha_quality: u8,

    pub avif_quality: u8,
    pub avif_speed: u8,
    pub avif_subsample: AvifSubsample,

    pub jxl_quality: u8,
    pub jxl_effort: u8,
    pub jxl_exact_effort: u8,
    pub jxl_progressive: bool,

    pub png_level: u8,
    pub png_interlace: bool,
    pub png_optimise_alpha: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Lossy,
            format: Format::Auto,
            matte: [255, 255, 255],
            keep_original: false,
            resize_mode: ResizeMode::Original,
            percent: 50.0,
            width: None,
            height: None,
            fit: FitMode::Crop,
            no_enlarge: false,
            jpeg_quality: 80,
            jpeg_subsample: JpegSubsample::Auto,
            jpeg_progressive: true,
            webp_quality: 80,
            webp_method: 4,
            webp_alpha_quality: 100,
            avif_quality: 55,
            avif_speed: 8,
            avif_subsample: AvifSubsample::Yuv420,
            jxl_quality: 80,
            jxl_effort: 6,
            jxl_exact_effort: 6,
            jxl_progressive: false,
            png_level: 2,
            png_interlace: false,
            png_optimise_alpha: false,
        }
    }
}

impl Settings {
    pub fn resolved_format(&self) -> Format {
        match self.format {
            Format::Auto => Format::WebP,
            f => f,
        }
    }

    pub fn target_mode(&self, format: Format) -> Mode {
        match format {
            Format::Jpeg => Mode::Lossy,
            Format::Png => Mode::Lossless,
            _ => self.mode,
        }
    }

    pub fn target_mode_resolved(&self) -> Mode {
        self.target_mode(self.resolved_format())
    }

    /// Ensure the selected format is valid for the current mode after a mode switch.
    pub fn sanitize(&mut self) {
        if !self.format.supports_mode(self.mode) {
            self.format = Format::Auto;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn config_summary(&self, format: Format, mode: Mode) -> String {
        match format {
            Format::WebP => match mode {
                Mode::Lossless => format!("lossless · method {}", self.webp_method),
                Mode::Lossy => {
                    if self.webp_alpha_quality < 100 {
                        format!(
                            "q{} · method {} · alpha q{}",
                            self.webp_quality, self.webp_method, self.webp_alpha_quality
                        )
                    } else {
                        format!("q{} · method {}", self.webp_quality, self.webp_method)
                    }
                }
            },
            Format::Jpeg => format!(
                "q{} · {} · {}",
                self.jpeg_quality,
                self.jpeg_subsample.config_label(),
                if self.jpeg_progressive { "progressive" } else { "baseline" }
            ),
            Format::Avif => match mode {
                Mode::Lossless => format!("lossless · speed {}", self.avif_speed),
                Mode::Lossy => format!(
                    "q{} · speed {} · {}",
                    self.avif_quality,
                    self.avif_speed,
                    self.avif_subsample.config_label()
                ),
            },
            Format::Jxl => match mode {
                Mode::Lossless => format!("exact · effort {}", self.jxl_exact_effort),
                Mode::Lossy => format!(
                    "q{} · effort {}{}",
                    self.jxl_quality,
                    self.jxl_effort,
                    if self.jxl_progressive { " · progressive" } else { "" }
                ),
            },
            Format::Png => format!(
                "level {}{}{}",
                self.png_level,
                if self.png_interlace { " · interlace" } else { "" },
                if self.png_optimise_alpha { " · hidden RGB" } else { "" }
            ),
            Format::Auto => format!("Auto → {}", self.resolved_format().label()),
        }
    }

    pub fn alpha_warning(&self, alpha_count: usize, ready_count: usize) -> Option<(String, String)> {
        if alpha_count == 0 {
            return None;
        }
        let fmt = self.resolved_format();
        match fmt {
            Format::Jpeg => Some((
                "Transparency will be lost".into(),
                format!(
                    "{} of {} image{} {} transparent pixels. JPEG has no alpha channel, so they will be flattened onto your matte colour (#{}). Transparent areas become solid; soft edges blend into the matte.",
                    alpha_count,
                    ready_count,
                    if ready_count == 1 { "" } else { "s" },
                    if alpha_count == 1 { "has" } else { "have" },
                    hex_color(self.matte)
                ),
            )),
            Format::WebP if self.mode == Mode::Lossy && self.webp_alpha_quality < 100 => Some((
                "Alpha will be compressed lossily".into(),
                format!(
                    "Alpha quality is {}. {} contain{} transparency; lowering alpha quality can soften transparent edges. Set alpha quality to 100 to keep alpha lossless.",
                    self.webp_alpha_quality,
                    alpha_count,
                    if alpha_count == 1 { "s" } else { "" }
                ),
            )),
            Format::Png if self.png_optimise_alpha => Some((
                "Hidden RGB will change".into(),
                format!(
                    "Fully transparent pixels in {} image{} may have their invisible RGB values rewritten to compress better. Visible pixels and the alpha channel stay exact.",
                    alpha_count,
                    if alpha_count == 1 { "" } else { "s" }
                ),
            )),
            _ => None,
        }
    }
}

pub fn hex_color(c: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/* ───────────────────────────── input sniffing ───────────────────────────── */

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    Jpeg,
    Png,
    WebP,
    Avif,
    Jxl,
    Gif,
    Bmp,
    Tiff,
    Ico,
    Heic,
    Svg,
    Other,
}

impl InputKind {
    pub fn label(self) -> &'static str {
        match self {
            InputKind::Jpeg => "JPEG",
            InputKind::Png => "PNG",
            InputKind::WebP => "WebP",
            InputKind::Avif => "AVIF",
            InputKind::Jxl => "JPEG XL",
            InputKind::Gif => "GIF",
            InputKind::Bmp => "BMP",
            InputKind::Tiff => "TIFF",
            InputKind::Ico => "ICO",
            InputKind::Heic => "HEIC",
            InputKind::Svg => "SVG",
            InputKind::Other => "Image",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            InputKind::Jpeg => "jpg",
            InputKind::Png => "png",
            InputKind::WebP => "webp",
            InputKind::Avif => "avif",
            InputKind::Jxl => "jxl",
            InputKind::Gif => "gif",
            InputKind::Bmp => "bmp",
            InputKind::Tiff => "tiff",
            InputKind::Ico => "ico",
            InputKind::Heic => "heic",
            InputKind::Svg => "svg",
            InputKind::Other => "img",
        }
    }

    pub fn to_format(self) -> Option<Format> {
        match self {
            InputKind::Jpeg => Some(Format::Jpeg),
            InputKind::Png => Some(Format::Png),
            InputKind::WebP => Some(Format::WebP),
            InputKind::Avif => Some(Format::Avif),
            InputKind::Jxl => Some(Format::Jxl),
            _ => None,
        }
    }
}

/// Identify a file from its first bytes. Returns (kind, animated-first-frame flag).
pub fn sniff(bytes: &[u8]) -> (InputKind, bool) {
    let asc = |start: usize, len: usize| -> String {
        bytes
            .get(start..start + len)
            .unwrap_or(&[])
            .iter()
            .map(|&b| b as char)
            .collect()
    };

    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return (InputKind::Jpeg, false);
    }
    if bytes.len() >= 8
        && bytes[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
    {
        // APNG: acTL must appear before IDAT.
        let mut p = 8usize;
        let mut guard = 0;
        while p + 12 <= bytes.len() && guard < 200 {
            let len = u32::from_be_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]) as usize;
            let typ = asc(p + 4, 4);
            if typ == "acTL" {
                return (InputKind::Png, true);
            }
            if typ == "IDAT" || typ == "IEND" {
                break;
            }
            p = p.saturating_add(12).saturating_add(len);
            guard += 1;
        }
        return (InputKind::Png, false);
    }
    if bytes.len() >= 6 && (asc(0, 6) == "GIF87a" || asc(0, 6) == "GIF89a") {
        return (InputKind::Gif, true);
    }
    if bytes.len() >= 12 && asc(0, 4) == "RIFF" && asc(8, 4) == "WEBP" {
        let animated = asc(12, 4) == "VP8X" && bytes.len() >= 21 && (bytes[20] & 0x02) != 0;
        return (InputKind::WebP, animated);
    }
    if bytes.len() >= 12 && asc(4, 4) == "ftyp" {
        let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let mut brands = vec![asc(8, 4)];
        let limit = bytes.len().min(size.max(16)).min(128);
        let mut p = 16;
        while p + 4 <= limit {
            brands.push(asc(p, 4));
            p += 4;
        }
        if brands.iter().any(|b| b == "avif" || b == "avis") {
            return (InputKind::Avif, brands.iter().any(|b| b == "avis"));
        }
        if brands.iter().any(|b| {
            matches!(
                b.as_str(),
                "heic" | "heix" | "hevc" | "hevx" | "heim" | "heis" | "hevm" | "hevs" | "mif1" | "msf1"
            )
        }) {
            return (InputKind::Heic, false);
        }
    }
    if (bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0x0a)
        || (bytes.len() >= 12
            && bytes[..4] == [0, 0, 0, 0x0c]
            && asc(4, 4) == "JXL "
            && bytes[8..12] == [0x0d, 0x0a, 0x87, 0x0a])
    {
        return (InputKind::Jxl, false);
    }
    if bytes.len() >= 2 && asc(0, 2) == "BM" {
        return (InputKind::Bmp, false);
    }
    if bytes.len() >= 4
        && ((bytes[0] == 0x49 && bytes[1] == 0x49 && bytes[2] == 0x2a && bytes[3] == 0x00)
            || (bytes[0] == 0x4d && bytes[1] == 0x4d && bytes[2] == 0x00 && bytes[3] == 0x2a))
    {
        return (InputKind::Tiff, false);
    }
    if bytes.len() >= 4 && bytes[..4] == [0, 0, 1, 0] {
        return (InputKind::Ico, false);
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_lowercase();
    if head.contains("<svg") {
        return (InputKind::Svg, false);
    }
    (InputKind::Other, false)
}

pub fn extension_of(name: &str) -> Option<String> {
    let file = name.rsplit('/').next().unwrap_or(name);
    file.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|e| !e.is_empty())
}

/* ───────────────────────────── FFI bridge ───────────────────────────── */

unsafe extern "C" {
    fn sq_free(ptr: *mut c_void);
    fn sq_avif_encode(
        rgba: *const u8,
        width: c_int,
        height: c_int,
        quality: c_int,
        speed: c_int,
        subsample: c_int,
        lossless: c_int,
        out_data: *mut *mut u8,
        out_len: *mut usize,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn sq_avif_decode(
        data: *const u8,
        len: usize,
        out_rgba: *mut *mut u8,
        out_w: *mut c_int,
        out_h: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn sq_jxl_encode(
        rgba: *const u8,
        width: c_int,
        height: c_int,
        has_alpha: c_int,
        lossless: c_int,
        quality: f32,
        effort: c_int,
        progressive: c_int,
        out_data: *mut *mut u8,
        out_len: *mut usize,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn sq_jxl_decode(
        data: *const u8,
        len: usize,
        out_rgba: *mut *mut u8,
        out_w: *mut c_int,
        out_h: *mut c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
}

fn c_err(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn avif_encode_ffi(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    speed: u8,
    subsample: AvifSubsample,
    lossless: bool,
) -> Result<Vec<u8>, String> {
    let mut out: *mut u8 = std::ptr::null_mut();
    let mut len = 0usize;
    let mut err = [0 as c_char; 256];
    let ok = unsafe {
        sq_avif_encode(
            rgba.as_ptr(),
            width as c_int,
            height as c_int,
            quality as c_int,
            speed as c_int,
            subsample.code(),
            lossless as c_int,
            &mut out,
            &mut len,
            err.as_mut_ptr(),
            err.len(),
        )
    };
    if ok == 0 {
        return Err(format!("AVIF encoding failed: {}", c_err(&err)));
    }
    let bytes = unsafe { std::slice::from_raw_parts(out, len).to_vec() };
    unsafe { sq_free(out.cast()) };
    Ok(bytes)
}

fn avif_decode_ffi(data: &[u8]) -> Result<RgbaImage, String> {
    let mut out: *mut u8 = std::ptr::null_mut();
    let mut w = 0 as c_int;
    let mut h = 0 as c_int;
    let mut err = [0 as c_char; 256];
    let ok = unsafe {
        sq_avif_decode(
            data.as_ptr(),
            data.len(),
            &mut out,
            &mut w,
            &mut h,
            err.as_mut_ptr(),
            err.len(),
        )
    };
    if ok == 0 || out.is_null() || w <= 0 || h <= 0 {
        return Err(format!("AVIF decoding failed: {}", c_err(&err)));
    }
    let len = w as usize * h as usize * 4;
    let bytes = unsafe { std::slice::from_raw_parts(out, len).to_vec() };
    unsafe { sq_free(out.cast()) };
    RgbaImage::from_raw(w as u32, h as u32, bytes)
        .ok_or_else(|| "AVIF decoding produced invalid dimensions".to_string())
}

fn jxl_encode_ffi(
    rgba: &[u8],
    width: u32,
    height: u32,
    has_alpha: bool,
    lossless: bool,
    quality: u8,
    effort: u8,
    progressive: bool,
) -> Result<Vec<u8>, String> {
    let mut out: *mut u8 = std::ptr::null_mut();
    let mut len = 0usize;
    let mut err = [0 as c_char; 256];
    let ok = unsafe {
        sq_jxl_encode(
            rgba.as_ptr(),
            width as c_int,
            height as c_int,
            has_alpha as c_int,
            lossless as c_int,
            quality as f32,
            effort as c_int,
            progressive as c_int,
            &mut out,
            &mut len,
            err.as_mut_ptr(),
            err.len(),
        )
    };
    if ok == 0 {
        return Err(format!("JPEG XL encoding failed: {}", c_err(&err)));
    }
    let bytes = unsafe { std::slice::from_raw_parts(out, len).to_vec() };
    unsafe { sq_free(out.cast()) };
    Ok(bytes)
}

fn jxl_decode_ffi(data: &[u8]) -> Result<RgbaImage, String> {
    let mut out: *mut u8 = std::ptr::null_mut();
    let mut w = 0 as c_int;
    let mut h = 0 as c_int;
    let mut err = [0 as c_char; 256];
    let ok = unsafe {
        sq_jxl_decode(
            data.as_ptr(),
            data.len(),
            &mut out,
            &mut w,
            &mut h,
            err.as_mut_ptr(),
            err.len(),
        )
    };
    if ok == 0 || out.is_null() || w <= 0 || h <= 0 {
        return Err(format!("JPEG XL decoding failed: {}", c_err(&err)));
    }
    let len = w as usize * h as usize * 4;
    let bytes = unsafe { std::slice::from_raw_parts(out, len).to_vec() };
    unsafe { sq_free(out.cast()) };
    RgbaImage::from_raw(w as u32, h as u32, bytes)
        .ok_or_else(|| "JPEG XL decoding produced invalid dimensions".to_string())
}

/* ───────────────────────────── decoding inputs ───────────────────────────── */

fn decode_with_image(bytes: &[u8]) -> Result<RgbaImage, String> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Could not read image header: {e}"))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("Could not start image decoder: {e}"))?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("Could not decode image: {e}"))?;
    img.apply_orientation(orientation);
    Ok(img.to_rgba8())
}

fn decode_input(bytes: &[u8], kind: InputKind) -> Result<RgbaImage, String> {
    match kind {
        InputKind::Avif => avif_decode_ffi(bytes),
        InputKind::Jxl => jxl_decode_ffi(bytes),
        InputKind::Heic => Err("HEIC/HEIF can’t be decoded by this build. Convert it to JPEG or PNG first.".into()),
        InputKind::Svg => Err("SVG isn’t rasterized in the desktop build. Convert it to PNG or JPEG first.".into()),
        _ => decode_with_image(bytes),
    }
}

pub fn scan_alpha(rgba: &RgbaImage) -> bool {
    rgba.as_raw().chunks_exact(4).any(|px| px[3] != 255)
}

fn flatten_onto(rgba: &RgbaImage, matte: [u8; 3]) -> RgbaImage {
    let mut out = RgbaImage::new(rgba.width(), rgba.height());
    for (dst, src) in out.pixels_mut().zip(rgba.pixels()) {
        let a = src[3] as u32;
        let inv = 255 - a;
        let blend = |c: u8, m: u8| -> u8 { ((c as u32 * a + m as u32 * inv + 127) / 255) as u8 };
        *dst = image::Rgba([blend(src[0], matte[0]), blend(src[1], matte[1]), blend(src[2], matte[2]), 255]);
    }
    out
}

fn resize_rgba(src: &RgbaImage, crop: Option<(f64, f64, f64, f64)>, w: u32, h: u32) -> Result<RgbaImage, String> {
    if w == 0 || h == 0 {
        return Err("Output dimensions must be positive.".into());
    }
    let mut dst = RgbaImage::new(w, h);
    let mut opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    if let Some((left, top, cw, ch)) = crop {
        opts = opts.crop(left, top, cw, ch);
    }
    let mut resizer = Resizer::new();
    resizer
        .resize(src, &mut dst, &opts)
        .map_err(|e| format!("Resizing failed: {e}"))?;
    Ok(dst)
}

fn make_thumbnail_png(rgba: &RgbaImage, max_side: u32) -> Result<Vec<u8>, String> {
    let scale = (max_side as f64 / rgba.width().max(rgba.height()) as f64).min(1.0);
    let tw = ((rgba.width() as f64 * scale).round() as u32).max(1);
    let th = ((rgba.height() as f64 * scale).round() as u32).max(1);
    let thumb = resize_rgba(rgba, None, tw, th)?;
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilterType::Adaptive)
        .write_image(thumb.as_raw(), tw, th, ExtendedColorType::Rgba8)
        .map_err(|e| format!("Thumbnail encoding failed: {e}"))?;
    Ok(out)
}

/// A loaded input image (bytes + metadata + carousel thumbnail).
#[derive(Clone, Debug)]
pub struct SourceImage {
    pub name: String,
    pub bytes: Arc<Vec<u8>>,
    pub kind: InputKind,
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub animated: bool,
    pub thumb_png: Vec<u8>,
}

impl SourceImage {
    pub fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub fn label(&self) -> &'static str {
        self.kind.label()
    }

    pub fn ext(&self) -> String {
        extension_of(&self.name).unwrap_or_else(|| self.kind.ext().to_string())
    }
}

/// Decode an input file fully and build its metadata + thumbnail.
pub fn load_source(name: String, bytes: Vec<u8>) -> Result<SourceImage, String> {
    if bytes.is_empty() {
        return Err("The file is empty.".into());
    }
    let (kind, mut animated) = sniff(&bytes);
    if kind == InputKind::Gif {
        animated = true;
    }
    if kind == InputKind::Heic {
        return Err("HEIC/HEIF can’t be decoded by this build. Convert it to JPEG or PNG first.".into());
    }
    if kind == InputKind::Svg {
        return Err("SVG isn’t rasterized in the desktop build. Convert it to PNG or JPEG first.".into());
    }
    if kind == InputKind::Other {
        return Err("Couldn’t identify this file as an image. It may be corrupted or an unsupported format.".into());
    }
    let rgba = decode_input(&bytes, kind).map_err(|e| {
        if e.starts_with("HEIC") || e.starts_with("SVG") || e.starts_with("Could not") || e.starts_with("AVIF") || e.starts_with("JPEG XL") {
            e
        } else {
            format!("Couldn’t decode this image. It may be corrupted or use an unsupported feature. ({e})")
        }
    })?;
    let (w, h) = rgba.dimensions();
    if !(1..=MAX_OUTPUT_SIDE * 2).contains(&w) || !(1..=MAX_OUTPUT_SIDE * 2).contains(&h) {
        return Err(format!("Image dimensions {}×{} are outside the supported range.", w, h));
    }
    let has_alpha = scan_alpha(&rgba);
    let thumb_png = make_thumbnail_png(&rgba, 232)?;
    Ok(SourceImage {
        name,
        bytes: Arc::new(bytes),
        kind,
        width: w,
        height: h,
        has_alpha,
        animated,
        thumb_png,
    })
}

/// Sniff + decode arbitrary encoded bytes (used by the quality review).
pub fn decode_any(bytes: &[u8]) -> Result<RgbaImage, String> {
    let (kind, _) = sniff(bytes);
    decode_input(bytes, kind)
}

/// Decode encoded bytes (result or original) into a fast PNG for GPUI's image element.
/// Returns (png_bytes, width, height).
pub fn preview_png_from_encoded(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let rgba = decode_any(bytes)?;
    let (w, h) = rgba.dimensions();
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, PngFilterType::Adaptive)
        .write_image(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)
        .map_err(|e| format!("Could not prepare preview image: {e}"))?;
    Ok((png, w, h))
}

/// Build a SourceImage from raw RGBA bytes (used for clipboard paste).
pub fn source_from_rgba(name: String, width: u32, height: u32, rgba: Vec<u8>) -> Result<SourceImage, String> {
    if width == 0 || height == 0 {
        return Err("The pasted image has no pixels.".into());
    }
    let rgba = RgbaImage::from_raw(width, height, rgba).ok_or_else(|| "The pasted image data has the wrong size.".to_string())?;
    let has_alpha = scan_alpha(&rgba);
    let thumb_png = make_thumbnail_png(&rgba, 232)?;
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, PngFilterType::Adaptive)
        .write_image(rgba.as_raw(), width, height, ExtendedColorType::Rgba8)
        .map_err(|e| format!("Could not store the pasted image: {e}"))?;
    Ok(SourceImage {
        name,
        bytes: Arc::new(png),
        kind: InputKind::Png,
        width,
        height,
        has_alpha,
        animated: false,
        thumb_png,
    })
}

/* ───────────────────────────── geometry planning ───────────────────────────── */

#[derive(Clone, Debug)]
pub struct Plan {
    pub out_w: u32,
    pub out_h: u32,
    /// Source crop window in source pixels, when a crop is needed.
    pub crop: Option<(f64, f64, f64, f64)>,
    pub dst_x: u32,
    pub dst_y: u32,
    pub dst_w: u32,
    pub dst_h: u32,
    pub transformed: bool,
    pub fill_matte: bool,
}

impl Plan {
    pub fn is_identity(&self, iw: u32, ih: u32) -> bool {
        self.out_w == iw && self.out_h == ih && self.crop.is_none() && self.dst_x == 0 && self.dst_y == 0
    }
}

/// Compute output dimensions and framing. Mirrors the web build's planner.
pub fn compute_plan(iw: u32, ih: u32, settings: &Settings, fill_matte: bool) -> Plan {
    let full = Plan {
        out_w: iw,
        out_h: ih,
        crop: None,
        dst_x: 0,
        dst_y: 0,
        dst_w: iw,
        dst_h: ih,
        transformed: false,
        fill_matte,
    };
    if iw == 0 || ih == 0 || settings.resize_mode == ResizeMode::Original {
        return full;
    }

    if settings.resize_mode == ResizeMode::Percent {
        let mut s = settings.percent / 100.0;
        if !s.is_finite() || s <= 0.0 {
            return full;
        }
        if settings.no_enlarge {
            s = s.min(1.0);
        }
        let ow = ((iw as f64 * s).round() as u32).max(1);
        let oh = ((ih as f64 * s).round() as u32).max(1);
        return Plan {
            out_w: ow,
            out_h: oh,
            dst_w: ow,
            dst_h: oh,
            transformed: ow != iw || oh != ih,
            ..full
        };
    }

    // Dimensions mode
    let w = settings.width.filter(|&w| w > 0);
    let h = settings.height.filter(|&h| h > 0);
    if w.is_none() && h.is_none() {
        return full;
    }
    let no_enlarge = settings.no_enlarge;

    if let (Some(w), None) = (w, h) {
        let mut s = w as f64 / iw as f64;
        if no_enlarge {
            s = s.min(1.0);
        }
        let ow = if no_enlarge { ((iw as f64 * s).round() as u32).max(1) } else { w };
        let oh = ((ih as f64 * s).round() as u32).max(1);
        return Plan { out_w: ow, out_h: oh, dst_w: ow, dst_h: oh, transformed: ow != iw || oh != ih, ..full };
    }
    if let (None, Some(h)) = (w, h) {
        let mut s = h as f64 / ih as f64;
        if no_enlarge {
            s = s.min(1.0);
        }
        let oh = if no_enlarge { ((ih as f64 * s).round() as u32).max(1) } else { h };
        let ow = ((iw as f64 * s).round() as u32).max(1);
        return Plan { out_w: ow, out_h: oh, dst_w: ow, dst_h: oh, transformed: ow != iw || oh != ih, ..full };
    }

    let (w, h) = (w.unwrap(), h.unwrap());
    match settings.fit {
        FitMode::Contain => {
            let mut s = (w as f64 / iw as f64).min(h as f64 / ih as f64);
            if no_enlarge {
                s = s.min(1.0);
            }
            let dst_w = ((iw as f64 * s).round() as u32).max(1).min(w);
            let dst_h = ((ih as f64 * s).round() as u32).max(1).min(h);
            let dst_x = (w - dst_w) / 2;
            let dst_y = (h - dst_h) / 2;
            Plan {
                out_w: w,
                out_h: h,
                crop: None,
                dst_x,
                dst_y,
                dst_w,
                dst_h,
                transformed: dst_x != 0 || dst_y != 0 || dst_w != iw || dst_h != ih || w != iw || h != ih,
                fill_matte,
            }
        }
        FitMode::Skew => {
            let mut sx = w as f64 / iw as f64;
            let mut sy = h as f64 / ih as f64;
            if no_enlarge {
                sx = sx.min(1.0);
                sy = sy.min(1.0);
            }
            let ow = if no_enlarge { ((iw as f64 * sx).round() as u32).max(1) } else { w };
            let oh = if no_enlarge { ((ih as f64 * sy).round() as u32).max(1) } else { h };
            Plan { out_w: ow, out_h: oh, dst_w: ow, dst_h: oh, transformed: ow != iw || oh != ih, ..full }
        }
        FitMode::Crop => {
            let aspect = w as f64 / h as f64;
            let crop_w = (iw as f64).min(ih as f64 * aspect);
            let crop_h = crop_w / aspect;
            let scale = w as f64 / crop_w;
            let capped = no_enlarge && scale > 1.0;
            let (ow, oh) = if capped {
                ((crop_w.round() as u32).max(1), (crop_h.round() as u32).max(1))
            } else {
                (w, h)
            };
            let left = ((iw as f64 - crop_w) / 2.0).max(0.0);
            let top = ((ih as f64 - crop_h) / 2.0).max(0.0);
            Plan {
                out_w: ow,
                out_h: oh,
                crop: Some((left, top, crop_w, crop_h)),
                dst_x: 0,
                dst_y: 0,
                dst_w: ow,
                dst_h: oh,
                transformed: true,
                fill_matte,
            }
        }
    }
}

pub fn validate_plan(plan: &Plan) -> Result<(), String> {
    if plan.out_w > MAX_OUTPUT_SIDE || plan.out_h > MAX_OUTPUT_SIDE {
        return Err(format!(
            "Output would be {}×{}px; the limit is {}px per side.",
            plan.out_w, plan.out_h, MAX_OUTPUT_SIDE
        ));
    }
    if plan.out_w as u64 * plan.out_h as u64 > MAX_OUTPUT_PIXELS {
        return Err(format!(
            "Output would be {:.1} megapixels; the limit is {} MP.",
            plan.out_w as f64 * plan.out_h as f64 / 1_000_000.0,
            MAX_OUTPUT_PIXELS / 1_000_000
        ));
    }
    Ok(())
}

/* ───────────────────────────── render + encode ───────────────────────────── */

/// Render the input image according to the current geometry for a target format.
pub fn render_for(
    source: &RgbaImage,
    settings: &Settings,
    target: Format,
) -> Result<(RgbaImage, Plan), String> {
    let (iw, ih) = source.dimensions();
    let flatten = target == Format::Jpeg;
    let plan = compute_plan(iw, ih, settings, flatten);
    validate_plan(&plan)?;

    let prepared: RgbaImage = if flatten {
        flatten_onto(source, settings.matte)
    } else {
        source.clone()
    };
    let matte_rgba = [settings.matte[0], settings.matte[1], settings.matte[2], 255];

    if plan.crop.is_some() {
        let (l, t, cw, ch) = plan.crop.unwrap();
        let resized = resize_rgba(&prepared, Some((l, t, cw, ch)), plan.out_w, plan.out_h)?;
        return Ok((resized, plan));
    }

    let needs_resize = plan.out_w != iw
        || plan.out_h != ih
        || plan.dst_w != plan.out_w
        || plan.dst_h != plan.out_h
        || (!flatten && plan.fill_matte);
    let dst_is_full = plan.dst_x == 0
        && plan.dst_y == 0
        && plan.dst_w == plan.out_w
        && plan.dst_h == plan.out_h
        && plan.out_w == plan.dst_w
        && plan.out_h == plan.dst_h;

    if dst_is_full && plan.out_w == plan.dst_w && plan.out_h == plan.dst_h && plan.crop.is_none() {
        // Crop is None here. If the destination fills the canvas, resizing full source -> out is the whole job.
        if needs_resize || plan.transformed {
            let resized = resize_rgba(&prepared, None, plan.out_w, plan.out_h)?;
            let mut out = RgbaImage::new(plan.out_w, plan.out_h);
            replace(&mut out, &resized, 0, 0);
            return Ok((out, plan));
        }
        return Ok((prepared, plan));
    }

    // Contain mode with padding
    let mut canvas = RgbaImage::from_pixel(plan.out_w, plan.out_h, if flatten { image::Rgba(matte_rgba) } else { image::Rgba([0, 0, 0, 0]) });
    let resized = resize_rgba(&prepared, None, plan.dst_w, plan.dst_h)?;
    replace(&mut canvas, &resized, plan.dst_x as i64, plan.dst_y as i64);
    Ok((canvas, plan))
}

fn encode_jpeg(rgba: &RgbaImage, settings: &Settings) -> Result<Vec<u8>, String> {
    use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
    let q = settings.jpeg_quality.clamp(1, 100);
    let factor = match settings.jpeg_subsample {
        JpegSubsample::Auto => {
            if q >= 95 {
                SamplingFactor::F_1_1
            } else {
                SamplingFactor::F_2_1
            }
        }
        JpegSubsample::Color444 => SamplingFactor::F_1_1,
        JpegSubsample::Color420 => SamplingFactor::F_2_2,
    };
    let mut out = Vec::new();
    {
        let mut enc = JpegEncoder::new(&mut out, q);
        enc.set_sampling_factor(factor);
        enc.set_progressive(settings.jpeg_progressive);
        enc.set_optimized_huffman_tables(true);
        enc.encode(rgba.as_raw(), rgba.width() as u16, rgba.height() as u16, JpegColorType::Rgba)
            .map_err(|e| format!("JPEG encoding failed: {e}"))?;
    }
    Ok(out)
}

fn encode_webp(rgba: &RgbaImage, mode: Mode, settings: &Settings) -> Result<Vec<u8>, String> {
    let lossless = mode == Mode::Lossless;
    let mut config = webp::WebPConfig::new().map_err(|_| "Could not initialise WebP config".to_string())?;
    config.lossless = if lossless { 1 } else { 0 };
    config.quality = settings.webp_quality.clamp(1, 100) as f32;
    config.method = settings.webp_method.clamp(0, 6) as c_int;
    config.alpha_quality = if lossless { 100 } else { settings.webp_alpha_quality.min(100) as c_int };
    config.alpha_compression = 1;
    config.exact = 0;
    let encoder = webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height());
    let mem = encoder
        .encode_advanced(&config)
        .map_err(|e| format!("WebP encoding failed: {e:?}"))?;
    Ok(mem.to_vec())
}

fn encode_avif(rgba: &RgbaImage, mode: Mode, settings: &Settings) -> Result<Vec<u8>, String> {
    avif_encode_ffi(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
        settings.avif_quality,
        settings.avif_speed,
        settings.avif_subsample,
        mode == Mode::Lossless,
    )
}

fn encode_jxl(rgba: &RgbaImage, mode: Mode, settings: &Settings) -> Result<Vec<u8>, String> {
    let lossless = mode == Mode::Lossless;
    let effort = if lossless { settings.jxl_exact_effort } else { settings.jxl_effort };
    let has_alpha = scan_alpha(rgba);
    jxl_encode_ffi(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
        has_alpha,
        lossless,
        settings.jxl_quality,
        effort,
        settings.jxl_progressive,
    )
}

fn encode_png(rgba: &RgbaImage, settings: &Settings) -> Result<Vec<u8>, String> {
    let level = settings.png_level.clamp(1, 4);
    let compression = match level {
        1 => CompressionType::Fast,
        2 => CompressionType::Level(6),
        3 => CompressionType::Best,
        _ => CompressionType::Best,
    };
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, compression, PngFilterType::Adaptive)
        .write_image(rgba.as_raw(), rgba.width(), rgba.height(), ExtendedColorType::Rgba8)
        .map_err(|e| format!("PNG encoding failed: {e}"))?;
    let mut opts = oxipng::Options::from_preset(level);
    opts.optimize_alpha = settings.png_optimise_alpha;
    opts.interlace = Some(settings.png_interlace);
    opts.strip = oxipng::StripChunks::Safe;
    match oxipng::optimize_from_memory(&png, &opts) {
        Ok(optimised) => Ok(optimised),
        Err(_) => Ok(png), // fall back to the already-valid PNG if the optimiser bails
    }
}

pub fn encode_rgba(rgba: &RgbaImage, format: Format, mode: Mode, settings: &Settings) -> Result<Vec<u8>, String> {
    match format {
        Format::Jpeg => encode_jpeg(rgba, settings),
        Format::WebP => encode_webp(rgba, mode, settings),
        Format::Avif => encode_avif(rgba, mode, settings),
        Format::Jxl => encode_jxl(rgba, mode, settings),
        Format::Png => encode_png(rgba, settings),
        Format::Auto => unreachable!("Auto must be resolved before encoding"),
    }
}

fn verify_magic(bytes: &[u8], format: Format) -> Result<(), String> {
    let (kind, _) = sniff(bytes);
    let ok = match format {
        Format::Jpeg => kind == InputKind::Jpeg,
        Format::Png => kind == InputKind::Png,
        Format::WebP => kind == InputKind::WebP,
        Format::Avif => kind == InputKind::Avif,
        Format::Jxl => kind == InputKind::Jxl,
        Format::Auto => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("The {} encoder returned unexpected data.", format.label()))
    }
}

#[derive(Clone, Debug)]
pub struct EncodedResult {
    pub bytes: Arc<Vec<u8>>,
    /// Planned output format.
    pub target_format: Format,
    pub mode: Mode,
    /// Format actually in `bytes` (source format when the original file was kept).
    pub actual_label: String,
    pub actual_format: Option<Format>,
    pub ext: String,
    pub width: u32,
    pub height: u32,
    pub fallback: bool,
    pub flattened: bool,
    pub transformed: bool,
    pub original_size: u64,
}

impl EncodedResult {
    pub fn size(&self) -> u64 {
        self.bytes.len() as u64
    }
    pub fn is_lossless(&self) -> bool {
        self.mode == Mode::Lossless
    }
}

/// Encode one source with the recipe. Handles keep-original fallback and magic verification.
pub fn encode_source(source: &SourceImage, settings: &Settings) -> Result<EncodedResult, String> {
    let target = settings.resolved_format();
    let mode = settings.target_mode(target);
    encode_source_as(source, settings, target, mode)
}

/// Encode one source with an explicit target format/mode (used by format comparison).
pub fn encode_source_as(
    source: &SourceImage,
    settings: &Settings,
    target: Format,
    mode: Mode,
) -> Result<EncodedResult, String> {
    if target == Format::Auto {
        return Err("Auto cannot be encoded directly".into());
    }
    let input = decode_input(&source.bytes, source.kind)?;
    let (rendered, plan) = render_for(&input, settings, target)?;
    let bytes = encode_rgba(&rendered, target, mode, settings)?;
    verify_magic(&bytes, target)?;

    let flattening = target == Format::Jpeg && source.has_alpha;
    let can_fallback = settings.keep_original && !plan.transformed && !flattening;
    if can_fallback && bytes.len() as u64 >= source.bytes.len() as u64 {
        return Ok(EncodedResult {
            bytes: source.bytes.clone(),
            target_format: target,
            mode,
            actual_label: source.kind.label().to_string(),
            actual_format: source.kind.to_format(),
            ext: source.ext(),
            width: source.width,
            height: source.height,
            fallback: true,
            flattened: flattening,
            transformed: plan.transformed,
            original_size: source.size(),
        });
    }

    Ok(EncodedResult {
        bytes: Arc::new(bytes),
        target_format: target,
        mode,
        actual_label: target.label().to_string(),
        actual_format: Some(target),
        ext: target.ext().to_string(),
        width: plan.out_w,
        height: plan.out_h,
        fallback: false,
        flattened: flattening,
        transformed: plan.transformed,
        original_size: source.size(),
    })
}

/// Plan metadata for UI previews of dimensions without running a codec.
pub fn preview_plan(source: &SourceImage, settings: &Settings) -> Result<Plan, String> {
    let target = settings.resolved_format();
    let plan = compute_plan(source.width, source.height, settings, target == Format::Jpeg);
    validate_plan(&plan)?;
    Ok(plan)
}

/* ───────────────────────────── naming & helpers ───────────────────────────── */

pub fn output_filename(original_name: &str, ext: &str, fallback: bool) -> String {
    if fallback {
        return original_name.to_string();
    }
    let stem = match original_name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => original_name,
    };
    let sanitized: String = stem
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '-' } else { c })
        .collect();
    format!("{}-min.{}", sanitized.trim(), ext)
}

pub fn unique_zip_name(name: &str, taken: &mut std::collections::HashSet<String>) -> String {
    if taken.insert(name.to_string()) {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    let mut i = 2;
    loop {
        let candidate = format!("{stem}-{i}{ext}");
        if taken.insert(candidate.clone()) {
            return candidate;
        }
        i += 1;
    }
}

pub fn format_bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let kb = n as f64 / 1024.0;
    if n < 1024 * 1024 {
        return format!("{} KB", kb.round() as u64);
    }
    let mb = n as f64 / (1024.0 * 1024.0);
    if mb < 10.0 {
        format!("{mb:.2} MB")
    } else if mb < 100.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{mb:.0} MB")
    }
}

/// Signed percentage change from `before` to `after`, rounded; negative is savings.
pub fn delta_percent(after: u64, before: u64) -> i64 {
    if before == 0 {
        return 0;
    }
    (((after as f64 - before as f64) / before as f64) * 100.0).round() as i64
}

pub fn format_delta(after: u64, before: u64) -> String {
    let pct = delta_percent(after, before);
    if pct == 0 {
        "0%".to_string()
    } else if pct < 0 {
        format!("−{}%", -pct)
    } else {
        format!("+{}%", pct)
    }
}

/* ───────────────────────────── tests ───────────────────────────── */

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_image(w: u32, h: u32, alpha: bool) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            let r = (x * 255 / w.max(1)) as u8;
            let g = (y * 255 / h.max(1)) as u8;
            let b = ((x * 3 + y * 5) & 255) as u8;
            let a = if alpha && x < w / 4 { 128 } else if alpha && x < w / 2 { 0 } else { 255 };
            image::Rgba([r, g, b, a])
        })
    }

    fn source_for(rgba: &RgbaImage) -> SourceImage {
        let mut bytes = Vec::new();
        PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, PngFilterType::Adaptive)
            .write_image(rgba.as_raw(), rgba.width(), rgba.height(), ExtendedColorType::Rgba8)
            .unwrap();
        load_source("test.png".into(), bytes).unwrap()
    }

    #[test]
    fn plans_match_expected_geometry() {
        let mut s = Settings::default();
        assert_eq!((compute_plan(1600, 1067, &s, false).out_w, compute_plan(1600, 1067, &s, false).out_h), (1600, 1067));

        s.resize_mode = ResizeMode::Percent;
        s.percent = 50.0;
        let p = compute_plan(1600, 1067, &s, false);
        assert_eq!((p.out_w, p.out_h), (800, 534));

        s.percent = 200.0;
        s.no_enlarge = true;
        let p = compute_plan(1600, 1067, &s, false);
        assert_eq!((p.out_w, p.out_h), (1600, 1067));

        s.no_enlarge = false;
        s.resize_mode = ResizeMode::Dimensions;
        s.percent = 100.0;
        s.width = Some(500);
        s.height = Some(500);
        s.fit = FitMode::Crop;
        let p = compute_plan(1600, 1067, &s, false);
        assert_eq!((p.out_w, p.out_h), (500, 500));
        let (l, t, cw, ch) = p.crop.unwrap();
        // 1600×1067 -> square box: crop a centred 1067×1067 source window, then scale to 500×500.
        assert!((cw - 1067.0).abs() < 0.01 && (ch - 1067.0).abs() < 0.01);
        assert!((l - 266.5).abs() < 0.5 && t.abs() < 0.01);

        s.fit = FitMode::Contain;
        let p = compute_plan(1600, 1067, &s, false);
        assert_eq!((p.out_w, p.out_h), (500, 500));
        assert_eq!((p.dst_w, p.dst_h), (500, 333));
        assert_eq!((p.dst_x, p.dst_y), (0, 83));

        s.fit = FitMode::Skew;
        let p = compute_plan(1600, 1067, &s, false);
        assert_eq!((p.out_w, p.out_h, p.dst_w, p.dst_h), (500, 500, 500, 500));

        s.width = Some(800);
        s.height = None;
        s.no_enlarge = true;
        let p = compute_plan(1600, 1067, &s, false);
        assert_eq!((p.out_w, p.out_h), (800, 534));

        s.width = None;
        s.height = Some(300);
        let p = compute_plan(1600, 1067, &s, false);
        assert_eq!((p.out_w, p.out_h), (450, 300));

        s.no_enlarge = false;
        s.width = Some(3000);
        s.height = Some(2000);
        s.fit = FitMode::Crop;
        s.no_enlarge = true;
        let p = compute_plan(1200, 1200, &s, false);
        assert_eq!((p.out_w, p.out_h), (1200, 800));
    }

    #[test]
    fn lossy_formats_encode_with_valid_magic_and_decode() {
        let src = sample_image(160, 100, true);
        for f in [Format::Jpeg, Format::WebP, Format::Avif, Format::Jxl] {
            let mut s = Settings::default();
            s.format = f;
            s.jpeg_progressive = true;
            let bytes = encode_rgba(&src, f, Mode::Lossy, &s).unwrap_or_else(|e| panic!("{f:?}: {e}"));
            verify_magic(&bytes, f).unwrap_or_else(|e| panic!("{f:?}: {e}"));
            assert!(bytes.len() > 32, "{f:?} produced suspiciously tiny output");
            let decoded = decode_any(&bytes).unwrap_or_else(|e| panic!("decode {f:?}: {e}"));
            assert_eq!(decoded.dimensions(), (160, 100), "{f:?}");
        }
    }

    #[test]
    fn lossless_webp_and_jxl_are_exact_on_textured_content() {
        // Pseudo-random texture is hard to compress lossily; only a true lossless path can round-trip it exactly.
        let mut state: u32 = 0x1234_5678;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let src = RgbaImage::from_fn(128, 96, |_, _| {
            let v = next();
            image::Rgba([(v & 255) as u8, ((v >> 8) & 255) as u8, ((v >> 16) & 255) as u8, 255])
        });
        let s = Settings::default();
        for f in [Format::Png, Format::WebP, Format::Jxl] {
            let bytes = encode_rgba(&src, f, Mode::Lossless, &s).unwrap_or_else(|e| panic!("{f:?}: {e}"));
            let decoded = decode_any(&bytes).unwrap_or_else(|e| panic!("decode {f:?}: {e}"));
            assert_eq!(decoded.as_raw(), src.as_raw(), "{f:?} lossless must be bit-exact on textured content");
        }
        let avif = encode_rgba(&src, Format::Avif, Mode::Lossless, &s).unwrap();
        let decoded = decode_any(&avif).unwrap();
        let max_diff = src.as_raw().iter().zip(decoded.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(max_diff <= 1, "AVIF lossless RGB→YUV rounding should stay within ±1 (got {max_diff})");
    }

    #[test]
    fn lossless_formats_roundtrip_pixels() {
        let src = sample_image(96, 64, false);
        for f in [Format::Png, Format::WebP, Format::Jxl, Format::Avif] {
            let mut s = Settings::default();
            let bytes = encode_rgba(&src, f, Mode::Lossless, &s).unwrap_or_else(|e| panic!("{f:?}: {e}"));
            verify_magic(&bytes, f).unwrap_or_else(|e| panic!("{f:?}: {e}"));
            let decoded = decode_any(&bytes).unwrap_or_else(|e| panic!("decode {f:?}: {e}"));
            let max_diff = src.as_raw().iter().zip(decoded.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            s.keep_original = false;
            eprintln!("lossless {f:?}: {} bytes, max pixel diff {max_diff}", bytes.len());
            if f == Format::Avif || f == Format::Jxl || f == Format::Png || f == Format::WebP {
                assert!(max_diff <= 1, "{f:?} lossless max diff {max_diff}");
            }
        }
    }

    #[test]
    fn png_lossless_is_bit_exact_including_alpha() {
        let src = sample_image(64, 48, true);
        let s = Settings::default();
        let bytes = encode_rgba(&src, Format::Png, Mode::Lossless, &s).unwrap();
        let decoded = decode_any(&bytes).unwrap();
        assert_eq!(src.as_raw(), decoded.as_raw());
    }

    #[test]
    fn jpeg_flattens_alpha_onto_matte() {
        let src = RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 0]));
        let mut s = Settings::default();
        s.matte = [0, 0, 0];
        let (rendered, plan) = render_for(&src, &s, Format::Jpeg).unwrap();
        assert!(plan.fill_matte);
        assert!(rendered.pixels().all(|p| p[3] == 255));
        assert!(rendered.pixels().all(|p| p[0] <= 2 && p[1] <= 2 && p[2] <= 2));
        let (kept, _) = render_for(&src, &s, Format::WebP).unwrap();
        assert_eq!(kept.get_pixel(0, 0)[3], 0);
    }

    #[test]
    fn contain_pads_and_crop_centres() {
        let src = RgbaImage::from_pixel(160, 100, image::Rgba([255, 0, 0, 255]));
        let mut s = Settings::default();
        s.resize_mode = ResizeMode::Dimensions;
        s.width = Some(100);
        s.height = Some(100);
        s.fit = FitMode::Contain;
        let (out, plan) = render_for(&src, &s, Format::Png).unwrap();
        assert_eq!(out.dimensions(), (100, 100));
        assert_eq!((plan.dst_w, plan.dst_h, plan.dst_y), (100, 63, 18));
        assert_eq!(out.get_pixel(50, 0)[3], 0);
        assert_eq!(out.get_pixel(50, 50)[0], 255);

        s.fit = FitMode::Skew;
        let (out, _) = render_for(&src, &s, Format::Png).unwrap();
        assert_eq!(out.dimensions(), (100, 100));
        assert_eq!(out.get_pixel(0, 0)[3], 255);

        let src2 = RgbaImage::from_fn(200, 100, |x, _| image::Rgba([if x < 50 || x >= 150 { 0 } else { 255 }, 0, 0, 255]));
        s.fit = FitMode::Crop;
        let (out, plan) = render_for(&src2, &s, Format::Png).unwrap();
        assert_eq!(out.dimensions(), (100, 100));
        assert!(plan.crop.is_some());
        assert_eq!(out.get_pixel(0, 0)[0], 255, "centre crop should drop the black side bands");
    }

    #[test]
    fn fallback_keeps_original_only_when_smaller_or_equal_and_safe() {
        // A 4x4 poor "kept original" case: force a format that inflates.
        let src = sample_image(64, 48, false);
        let source = source_for(&src);
        let mut s = Settings::default();
        s.format = Format::Png;
        s.keep_original = true;
        let r = encode_source(&source, &s).unwrap();
        // PNG of an uncompressed gradient is larger than PNG source? Both are PNG, compare logic must hold:
        if r.fallback {
            assert_eq!(r.bytes.as_slice(), source.bytes.as_slice());
            assert!(r.size() >= source.size().saturating_sub(1));
        }

        s.keep_original = false;
        let r = encode_source(&source, &s).unwrap();
        assert!(!r.fallback);
        assert_eq!(r.actual_format, Some(Format::Png));

        // With JPEG flattening (alpha present), fallback is never applied.
        let alpha_src = sample_image(64, 48, true);
        let alpha_source = source_for(&alpha_src);
        let mut sj = Settings::default();
        sj.format = Format::Jpeg;
        sj.keep_original = true;
        let r = encode_source(&alpha_source, &sj).unwrap();
        assert!(!r.fallback);
        assert!(r.flattened);
    }

    #[test]
    fn settings_sanitize_and_config_summary() {
        let mut s = Settings::default();
        s.mode = Mode::Lossless;
        s.format = Format::Jpeg;
        s.sanitize();
        assert_eq!(s.format, Format::Auto);
        assert_eq!(s.resolved_format(), Format::WebP);
        s.format = Format::Png;
        s.mode = Mode::Lossy;
        s.sanitize();
        assert_eq!(s.format, Format::Auto);
        let mut d = Settings::default();
        d.format = Format::Jpeg;
        assert_eq!(d.config_summary(Format::Jpeg, Mode::Lossy), "q80 · auto chroma · progressive");
        d.reset();
        assert_eq!(d.format, Format::Auto);
    }

    #[test]
    fn output_names_are_safe_and_unique() {
        assert_eq!(output_filename("photo.jpg", "webp", false), "photo-min.webp");
        assert_eq!(output_filename("photo.jpg", "jpg", true), "photo.jpg");
        assert_eq!(output_filename("a/b:c*?.png", "webp", false), "a-b-c---min.webp");
        let mut taken = std::collections::HashSet::new();
        assert_eq!(unique_zip_name("a-min.webp", &mut taken), "a-min.webp");
        assert_eq!(unique_zip_name("a-min.webp", &mut taken), "a-min-2.webp");
    }
}
