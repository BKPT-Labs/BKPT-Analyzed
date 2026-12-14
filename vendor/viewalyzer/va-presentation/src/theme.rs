// SPDX-License-Identifier: GPL-3.0-or-later
//! Palette lifted from ViewAlyzer-App `Source/Theme/VAColours.h` (Dark / Graphite / Light).

use gpui::{rgb, Rgba};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ThemeKind {
    Dark,
    Graphite,
    Light,
}

impl ThemeKind {
    pub fn next(self) -> Self {
        match self {
            ThemeKind::Dark => ThemeKind::Graphite,
            ThemeKind::Graphite => ThemeKind::Light,
            ThemeKind::Light => ThemeKind::Dark,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            ThemeKind::Dark => "Dark",
            ThemeKind::Graphite => "Graphite",
            ThemeKind::Light => "Light",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub app_background: Rgba,
    pub sidebar_bg: Rgba,
    pub sidebar_border: Rgba,
    pub pane_bg: Rgba,
    pub pane_border: Rgba,
    pub pane_header_bg: Rgba,
    pub card_bg: Rgba,
    pub card_border: Rgba,
    pub card_active_bg: Rgba,
    pub card_active_border: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub text_title: Rgba,
    pub accent_blue: Rgba,
    pub accent_green: Rgba,
    pub accent_red: Rgba,
    pub accent_amber: Rgba,
    pub accent_purple: Rgba,
    pub divider: Rgba,
    pub input_bg: Rgba,
    pub input_border: Rgba,
    pub toggle_off: Rgba,
    pub toggle_thumb: Rgba,
    pub glass_bg: Rgba,
    pub glass_border: Rgba,
}

impl Palette {
    pub fn for_theme(kind: ThemeKind) -> Palette {
        match kind {
            ThemeKind::Dark => Palette {
                app_background: rgb(0x101216),
                sidebar_bg: rgb(0x14161A),
                sidebar_border: rgb(0x24272E),
                pane_bg: rgb(0x17191E),
                pane_border: rgb(0x262931),
                pane_header_bg: rgb(0x181A1F),
                card_bg: rgb(0x1B1E24),
                card_border: rgb(0x2A2E37),
                card_active_bg: rgb(0x202630),
                card_active_border: rgb(0x3A4C68),
                text_primary: rgb(0xD5D8DE),
                text_secondary: rgb(0x8D929D),
                text_muted: rgb(0x585D68),
                text_title: rgb(0xE2E5EA),
                accent_blue: rgb(0x4E80C9),
                accent_green: rgb(0x58B97A),
                accent_red: rgb(0xE05B4F),
                accent_amber: rgb(0xE4A33B),
                accent_purple: rgb(0x9B6FD0),
                divider: rgb(0x24272E),
                input_bg: rgb(0x1A1D23),
                input_border: rgb(0x2B2F38),
                toggle_off: rgb(0x30343D),
                toggle_thumb: rgb(0xD9DCE2),
                glass_bg: rgb(0x1A1C21),
                glass_border: rgb(0x262931),
            },
            ThemeKind::Graphite => Palette {
                app_background: rgb(0x121212),
                sidebar_bg: rgb(0x161616),
                sidebar_border: rgb(0x262626),
                pane_bg: rgb(0x191919),
                pane_border: rgb(0x282828),
                pane_header_bg: rgb(0x1A1A1A),
                card_bg: rgb(0x1D1D1D),
                card_border: rgb(0x2D2D2D),
                card_active_bg: rgb(0x252525),
                card_active_border: rgb(0x3A4C68),
                text_primary: rgb(0xD8D8D8),
                text_secondary: rgb(0x909090),
                text_muted: rgb(0x5B5B5B),
                text_title: rgb(0xE4E4E4),
                accent_blue: rgb(0x4E80C9),
                accent_green: rgb(0x58B97A),
                accent_red: rgb(0xE05B4F),
                accent_amber: rgb(0xE4A33B),
                accent_purple: rgb(0x9B6FD0),
                divider: rgb(0x262626),
                input_bg: rgb(0x1B1B1B),
                input_border: rgb(0x2E2E2E),
                toggle_off: rgb(0x333333),
                toggle_thumb: rgb(0xDBDBDB),
                glass_bg: rgb(0x1C1C1C),
                glass_border: rgb(0x282828),
            },
            ThemeKind::Light => Palette {
                app_background: rgb(0xF5F5F5),
                sidebar_bg: rgb(0xF8F8F8),
                sidebar_border: rgb(0xE0E0E0),
                pane_bg: rgb(0xFFFFFF),
                pane_border: rgb(0xE0E0E0),
                pane_header_bg: rgb(0xF0F2F5),
                card_bg: rgb(0xFFFFFF),
                card_border: rgb(0xE0E0E0),
                card_active_bg: rgb(0xF0F0F0),
                card_active_border: rgb(0x333333),
                text_primary: rgb(0x1A1A1A),
                text_secondary: rgb(0x5F6368),
                text_muted: rgb(0x9AA0A6),
                text_title: rgb(0x202124),
                accent_blue: rgb(0x333333),
                accent_green: rgb(0x1E8E3E),
                accent_red: rgb(0xD93025),
                accent_amber: rgb(0xF9AB00),
                accent_purple: rgb(0x7A4FB8),
                divider: rgb(0xE0E0E0),
                input_bg: rgb(0xF1F3F4),
                input_border: rgb(0xDADCE0),
                toggle_off: rgb(0xDADCE0),
                toggle_thumb: rgb(0xFFFFFF),
                glass_bg: rgb(0xF8F8F8),
                glass_border: rgb(0xE0E0E0),
            },
        }
    }
}

/// Same colour with a different alpha (0.0 .. 1.0).
pub fn alpha(mut c: Rgba, a: f32) -> Rgba {
    c.a = a;
    c
}

/// App-wide theme selection, readable from any entity via `current_palette(cx)`.
pub struct ThemeGlobal(pub ThemeKind);
impl gpui::Global for ThemeGlobal {}

impl gpui::Global for Palette {}

pub fn current_palette(cx: &gpui::App) -> Palette {
    if let Some(palette) = cx.try_global::<Palette>() {
        return *palette;
    }
    let kind = cx
        .try_global::<ThemeGlobal>()
        .map(|g| g.0)
        .unwrap_or(ThemeKind::Dark);
    Palette::for_theme(kind)
}

// ---------------------------------------------------------------- UI scale (Ctrl +/- / 0)

thread_local! {
    static UI_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// Current UI scale factor (0.75 ..= 2.0, 0.05 steps), like MainComponent::uiScale.
pub fn ui_scale() -> f32 {
    UI_SCALE.with(|s| s.get())
}

/// Set the UI scale; returns the clamped/rounded value actually applied.
pub fn set_ui_scale(v: f32) -> f32 {
    let step = 0.05;
    let v = ((v / step).round() * step).clamp(0.75, 2.0);
    UI_SCALE.with(|s| s.set(v));
    v
}

/// Scaled pixels: every layout/text/icon size in the UI goes through this so
/// Ctrl +/- rescales the whole window (the "Electron effect").
#[inline]
pub fn sp(v: f32) -> gpui::Pixels {
    gpui::px(v * ui_scale())
}
