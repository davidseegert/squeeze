/* Dark creative-studio palette and small styling helpers shared by the GPUI views. */

use gpui::{FontWeight, Rgba, rgb};

/* Surfaces (darkest → raised) */
pub const PAPER: u32 = 0x131518;
pub const PAPER_DEEP: u32 = 0x1a1d22;
pub const SURFACE: u32 = 0x20242a;
pub const SURFACE2: u32 = 0x181b20;

/* Text and lines */
pub const INK: u32 = 0xe9edf3;
pub const INK_SOFT: u32 = 0xb3bcc9;
pub const MUTED: u32 = 0x7f8896;
pub const LINE: u32 = 0x2e343d;
pub const LINE_STRONG: u32 = 0x434c59;

/* Interactive accent (Photoshop-style blue) */
pub const ACCENT: u32 = 0x2f8fff;
pub const ACCENT_DEEP: u32 = 0x1f6fd9;
pub const ACCENT_SOFT: u32 = 0x172b45;
pub const ACCENT_INK: u32 = 0xffffff;

/* Semantic colours tuned for dark surfaces */
pub const LIME: u32 = 0xc8f169;
pub const GOOD: u32 = 0x5bd68a;
pub const GOOD_BG: u32 = 0x143322;
pub const WARN: u32 = 0xffb45c;
pub const WARN_BG: u32 = 0x3a2b15;
pub const WARN_LINE: u32 = 0x614a22;
pub const BAD: u32 = 0xff7b6b;
pub const BAD_BG: u32 = 0x3a201d;
pub const BLUE: u32 = 0x7bb8ff;
pub const BLUE_BG: u32 = 0x182b41;

/* Studio chrome */
pub const DARK: u32 = 0x101216;
pub const DARK_HEAD: u32 = 0x181b20;
pub const DARK_STAGE: u32 = 0x0d0f12;
pub const DARK_LINE: u32 = 0x2b313a;
pub const PAPER_LIGHT: u32 = 0xf2f5f9;

pub const SANS: &str = "Avenir Next";
pub const DISPLAY: &str = "Avenir Next";
pub const MONO: &str = "SF Mono";

pub fn c(hex: u32) -> Rgba {
    rgb(hex)
}

pub const fn weight_bold() -> FontWeight {
    FontWeight::BOLD
}

pub const fn weight_semibold() -> FontWeight {
    FontWeight::SEMIBOLD
}

/// Soft translucent overlay color helper (keeps things readable on dark panels).
pub fn alpha(hex: u32, a: f32) -> gpui::Hsla {
    rgb(hex).opacity(a).into()
}
