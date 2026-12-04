//! The ps5dl look: fonts, the light and dark color themes, and the few brand
//! colors the components don't have a slot for (cards, glow, status tints).

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, ThemeSet};
use gpui_kit::*;

pub const SANS: &str = "Inter";
pub const MONO: &str = "JetBrains Mono";

const FONTS: [&[u8]; 6] = [
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Inter-Bold.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
];

/// Loads the fonts and the ps5dl themes. Call once, before opening a window.
pub fn init(cx: &mut App) {
    if let Err(e) = cx
        .text_system()
        .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
    {
        eprintln!("ps5dl: couldn't load the bundled fonts: {e}");
    }

    let set: ThemeSet =
        serde_json::from_str(include_str!("../assets/theme.json")).expect("bundled theme.json");
    let theme = Theme::global_mut(cx);
    for config in set.themes {
        if config.mode.is_dark() {
            theme.dark_theme = Rc::new(config);
        } else {
            theme.light_theme = Rc::new(config);
        }
    }
    theme.notification.placement = Anchor::BottomRight;
    theme.notification.margins = gpui_kit::base::Edges {
        top: px(16.),
        right: px(16.),
        bottom: px(40.),
        left: px(16.),
    };
}

/// Switches between the light and dark theme to match the system, unless
/// `PS5DL_APPEARANCE=light` or `=dark` pins one (handy for screenshots).
pub fn sync(window: &mut Window, cx: &mut App) {
    match std::env::var("PS5DL_APPEARANCE").as_deref() {
        Ok("light") => Theme::change(ThemeMode::Light, Some(window), cx),
        Ok("dark") => Theme::change(ThemeMode::Dark, Some(window), cx),
        _ => Theme::sync_system_appearance(Some(window), cx),
    }
}

/// Is the app showing its dark theme?
pub fn is_dark(cx: &App) -> bool {
    cx.theme().mode.is_dark()
}

/// Numbers that line up while they change (progress, speed, sizes).
pub fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

/// Brand colors on top of the component theme.
#[derive(Clone, Copy)]
pub struct Palette {
    pub canvas: Hsla,
    pub card: Hsla,
    pub hero_top: Hsla,
    pub hero_bottom: Hsla,
    pub well: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub hero_border: Hsla,
    pub text1: Hsla,
    pub text2: Hsla,
    pub text3: Hsla,
    pub brand: Hsla,
    pub track: Hsla,
    pub fill_from: Hsla,
    pub fill_to: Hsla,
    pub light: Hsla,
    pub glow: Hsla,
    pub ok: Hsla,
    pub ok_bg: Hsla,
    pub warn: Hsla,
    pub warn_bg: Hsla,
    pub bad: Hsla,
    pub bad_bg: Hsla,
    pub info: Hsla,
    pub info_bg: Hsla,
    pub amber: Hsla,
    pub amber_light: Hsla,
    pub amber_dark: Hsla,
    pub shadow: Hsla,
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(hex).into();
    h.a = alpha;
    h
}

pub fn palette(cx: &App) -> Palette {
    if cx.theme().mode.is_dark() {
        Palette {
            canvas: c(0x0B0E17),
            card: c(0x121726),
            hero_top: c(0x161D30),
            hero_bottom: c(0x121726),
            well: c(0x0D111D),
            hover: c(0x1A2236),
            border: c(0x222B42),
            hero_border: ca(0x2F7BFF, 0.32),
            text1: c(0xF3F6FC),
            text2: c(0xA5B2CC),
            text3: c(0x6E7C99),
            brand: c(0x4D95FF),
            track: c(0x1C253B),
            fill_from: c(0x1D6BFF),
            fill_to: c(0x7CC4FF),
            light: c(0x7CC4FF),
            glow: ca(0x2F7BFF, 0.38),
            ok: c(0x4ADE80),
            ok_bg: ca(0x22C55E, 0.13),
            warn: c(0xFBBF24),
            warn_bg: ca(0xF59E0B, 0.13),
            bad: c(0xF87171),
            bad_bg: ca(0xEF4444, 0.13),
            info: c(0x7CB4FF),
            info_bg: ca(0x3B82FF, 0.14),
            amber: c(0xF59E0B),
            amber_light: c(0xFCD34D),
            amber_dark: c(0xD97706),
            shadow: ca(0x000000, 0.25),
        }
    } else {
        Palette {
            canvas: c(0xF2F4F8),
            card: c(0xFFFFFF),
            hero_top: c(0xFFFFFF),
            hero_bottom: c(0xF5F9FF),
            well: c(0xF4F6FA),
            hover: c(0xEEF3FC),
            border: c(0xDCE2EE),
            hero_border: ca(0x2F7BFF, 0.32),
            text1: c(0x0D1017),
            text2: c(0x434E63),
            text3: c(0x6B778E),
            brand: c(0x2F6BFF),
            track: c(0xE3EAF6),
            fill_from: c(0x1D6BFF),
            fill_to: c(0x7CC4FF),
            light: c(0x7CC4FF),
            glow: ca(0x2F7BFF, 0.26),
            ok: c(0x15803D),
            ok_bg: ca(0x16A34A, 0.10),
            warn: c(0xB45309),
            warn_bg: ca(0xD97706, 0.10),
            bad: c(0xB91C1C),
            bad_bg: ca(0xDC2626, 0.09),
            info: c(0x1D4ED8),
            info_bg: ca(0x2563EB, 0.09),
            amber: c(0xF59E0B),
            amber_light: c(0xFCD34D),
            amber_dark: c(0xD97706),
            shadow: ca(0x0D1017, 0.05),
        }
    }
}
