// SPDX-License-Identifier: GPL-3.0-or-later
//! Design tokens of the native "workbench" look (Studio docs/design/DESIGN_SPEC.md section 1), one
//! struct per theme, plus the UI-scale helper `sp()` that every size in the UI goes
//! through (mirrors ViewAlyzer-RS `theme.rs`).
//!
//! Field names stay the Electron CSS variable names (`--` dropped, `-` to `_`) so a
//! value can still be traced back to `design-system.ts`; the values are the native
//! edition's own. The one structural idea: three tones. `bg_deep` is the frame (top
//! bar), `surface` the bezel every panel and control sits on, `well` the recessed,
//! slightly rounded content areas (editor, terminal, inputs). The three palettes carry
//! ViewAlyzer-RS's surfaces, borders and text (`va-ui/src/theme.rs`: Dark, Graphite,
//! Light), so the embedded trace view and the IDE around it read as one window; the
//! ink accent, the status colours and the syntax colours are the workbench's own.
//! Chrome is monochrome
//! ink; colour means something.

use gpui::{point, px, BoxShadow, Rgba};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeKind {
    /// Deep, slightly cool greys (ViewAlyzer's Dark).
    Dark,
    /// Neutral greys with no colour cast (ViewAlyzer's Graphite).
    Graphite,
    /// Paper: white wells, near-black ink (ViewAlyzer's Light).
    Light,
}

impl ThemeKind {
    /// The next theme in the cycle Dark, Graphite, Light.
    pub fn toggled(self) -> Self {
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

/// The token set. See the module docs for the three-tone model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub kind: ThemeKind,
    /// Ink: the active / selected / primary colour. Monochrome by default (text-coloured
    /// in dark, near-black in light); a user accent replaces it.
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub accent_line: Rgba,
    /// The window background behind every panel (same tone as `surface`).
    pub bg: Rgba,
    /// The frame: header strip, overlays' input wells.
    pub bg_deep: Rgba,
    pub bg_grid: Rgba,
    /// Bezel: panels, tab strips, the gaps around wells.
    pub surface: Rgba,
    /// Panel heads, segmented-control tracks, popovers.
    pub surface_2: Rgba,
    /// Controls (buttons, key caps).
    pub surface_3: Rgba,
    pub surface_hover: Rgba,
    pub node: Rgba,
    pub node_head: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,
    pub border_faint: Rgba,
    pub text: Rgba,
    pub text_dim: Rgba,
    pub text_faint: Rgba,
    pub pill_bg: Rgba,
    pub pill_border: Rgba,
    pub track: Rgba,
    pub edge: Rgba,
    /// Recessed content: the code editor, terminal body, text inputs.
    pub well: Rgba,
    /// Same as `well` (kept for the gpui-component bridge and older call sites).
    pub editor_bg: Rgba,
    /// Explorer ink (light theme darkens rows/icons; dark uses text/text_faint).
    pub tree_row: Rgba,
    pub tree_icon: Rgba,
    // theme-independent status colours
    pub ok: Rgba,
    pub ok_soft: Rgba,
    pub warn: Rgba,
    pub warn_soft: Rgba,
    pub err: Rgba,
    pub err_soft: Rgba,
    pub info: Rgba,
    pub info_soft: Rgba,
    /// Brand red: attention ring, breakpoint dots, the short lockup bar.
    pub danger: Rgba,
    // editor syntax
    pub syn_kw: Rgba,
    pub syn_str: Rgba,
    pub syn_num: Rgba,
    pub syn_comment: Rgba,
    pub syn_fn: Rgba,
    pub syn_type: Rgba,
    pub syn_prop: Rgba,
    /// Active line wash: deliberately theme-neutral grey.
    pub active_line: Rgba,
}

/// Radii, unscaled logical px: slight on everything, a touch more on wells and
/// floating things. Major application regions use the larger enclosing frame.
#[allow(dead_code)]
pub const R_XS: f32 = 2.0;
pub const R_SM: f32 = 3.0;
pub const R_MD: f32 = 4.0;
pub const PANE_RADIUS: f32 = 6.0;
/// Wells (editor, terminal) and floating things (palette, menus, dialogs).
pub const R_LG: f32 = 8.0;

// ---------------------------------------------------------------- shell geometry

/// Top bar height (the ViewAlyzer-RS arrangement: cards left and right, capsule centre).
pub const HEADER_H: f32 = 50.0;
/// Top-bar card: icon over a caption.
pub const CARD_H: f32 = 38.0;
/// Bezel gap around a well.
pub const WELL_GAP: f32 = 6.0;
/// Minimal separation between bordered debug panes.
pub const PANE_GAP: f32 = 3.0;
/// Panel head height (explorer, dock, settings panels).
pub const HEAD_H: f32 = 30.0;
/// Editor tab strip height.
pub const TAB_H: f32 = 34.0;
/// Explorer row height.
pub const ROW_H: f32 = 24.0;
/// Resize handle: a hairline with a grab zone this wide centred on it.
pub const SPLIT_W: f32 = 7.0;

const fn c(hex: u32) -> Rgba {
    Rgba {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: 1.0,
    }
}

const fn ca(hex: u32, a: f32) -> Rgba {
    let mut v = c(hex);
    v.a = a;
    v
}

/// Same colour with a different alpha (0.0 .. 1.0).
pub fn alpha(mut v: Rgba, a: f32) -> Rgba {
    v.a = a;
    v
}

/// CSS `color-mix(in srgb, a p%, b)`.
pub fn mix(a: Rgba, b: Rgba, p: f32) -> Rgba {
    let q = 1.0 - p;
    Rgba {
        r: a.r * p + b.r * q,
        g: a.g * p + b.g * q,
        b: a.b * p + b.b * q,
        a: a.a * p + b.a * q,
    }
}

const STATUS: [Rgba; 9] = [
    c(0x4fbf7f),
    ca(0x4fbf7f, 0.14),
    c(0xe0b060),
    ca(0xe0b060, 0.14),
    c(0xdd6a6a),
    ca(0xdd6a6a, 0.14),
    c(0x16b1c4),
    ca(0x16b1c4, 0.16),
    c(0xe5484d),
];

impl Palette {
    pub fn for_theme(kind: ThemeKind) -> Palette {
        let [ok, ok_soft, warn, warn_soft, err, err_soft, info, info_soft, danger] = STATUS;
        match kind {
            // ViewAlyzer Dark: deep greys with a slight cool cast; frame and wells darkest.
            ThemeKind::Dark => {
                let ink = c(0xe2e5ea);
                let well = c(0x101216);
                Palette {
                    kind,
                    accent: ink,
                    accent_soft: ca(0xe2e5ea, 0.10),
                    accent_line: ca(0xe2e5ea, 0.38),
                    bg: c(0x14161a),
                    bg_deep: c(0x101216),
                    bg_grid: ca(0xffffff, 0.022),
                    surface: c(0x17191e),
                    surface_2: c(0x1b1e24),
                    surface_3: c(0x202630),
                    surface_hover: c(0x262c37),
                    node: c(0x17191e),
                    node_head: c(0x1b1e24),
                    border: c(0x262931),
                    border_strong: c(0x3a4050),
                    border_faint: c(0x24272e),
                    text: ink,
                    text_dim: c(0x8d929d),
                    text_faint: c(0x585d68),
                    pill_bg: ca(0xffffff, 0.04),
                    pill_border: c(0x262931),
                    track: c(0x262931),
                    edge: ca(0xffffff, 0.18),
                    well,
                    editor_bg: well,
                    tree_row: c(0xd5d8de),
                    tree_icon: c(0x585d68),
                    ok,
                    ok_soft,
                    warn,
                    warn_soft,
                    err,
                    err_soft,
                    info,
                    info_soft,
                    danger,
                    // Source is the one colourful thing on screen; the chrome stays grey.
                    syn_kw: c(0xc792ea),
                    syn_str: c(0x9ece6a),
                    syn_num: c(0xe0af68),
                    syn_comment: c(0x767c87),
                    syn_fn: c(0x7aa2f7),
                    syn_type: c(0xe5c07b),
                    syn_prop: c(0x73c7c7),
                    active_line: ca(0x7f7f7f, 0.06),
                }
            }
            // ViewAlyzer Graphite: the same ladder in neutral greys, no colour cast.
            ThemeKind::Graphite => {
                let ink = c(0xe4e4e4);
                let well = c(0x121212);
                Palette {
                    kind,
                    accent: ink,
                    accent_soft: ca(0xe4e4e4, 0.10),
                    accent_line: ca(0xe4e4e4, 0.38),
                    bg: c(0x161616),
                    bg_deep: c(0x121212),
                    bg_grid: ca(0xffffff, 0.022),
                    surface: c(0x191919),
                    surface_2: c(0x1d1d1d),
                    surface_3: c(0x252525),
                    surface_hover: c(0x2c2c2c),
                    node: c(0x191919),
                    node_head: c(0x1d1d1d),
                    border: c(0x282828),
                    border_strong: c(0x3a3a3a),
                    border_faint: c(0x262626),
                    text: ink,
                    text_dim: c(0x909090),
                    text_faint: c(0x5b5b5b),
                    pill_bg: ca(0xffffff, 0.04),
                    pill_border: c(0x282828),
                    track: c(0x282828),
                    edge: ca(0xffffff, 0.18),
                    well,
                    editor_bg: well,
                    tree_row: c(0xd8d8d8),
                    tree_icon: c(0x5b5b5b),
                    ok,
                    ok_soft,
                    warn,
                    warn_soft,
                    err,
                    err_soft,
                    info,
                    info_soft,
                    danger,
                    // Source is the one colourful thing on screen; the chrome stays grey.
                    syn_kw: c(0xc792ea),
                    syn_str: c(0x9ece6a),
                    syn_num: c(0xe0af68),
                    syn_comment: c(0x767c87),
                    syn_fn: c(0x7aa2f7),
                    syn_type: c(0xe5c07b),
                    syn_prop: c(0x73c7c7),
                    active_line: ca(0x7f7f7f, 0.06),
                }
            }
            // ViewAlyzer Light: paper greys, white wells, near-black ink.
            ThemeKind::Light => {
                let ink = c(0x1a1a1a);
                let well = c(0xffffff);
                Palette {
                    kind,
                    accent: ink,
                    accent_soft: ca(0x1a1a1a, 0.08),
                    accent_line: ca(0x1a1a1a, 0.32),
                    bg: c(0xf5f5f5),
                    bg_deep: c(0xeaeaea),
                    bg_grid: ca(0x1a1a1a, 0.06),
                    surface: c(0xf8f8f8),
                    surface_2: c(0xf0f2f5),
                    surface_3: c(0xe8eaee),
                    surface_hover: c(0xe0e3e8),
                    node: c(0xffffff),
                    node_head: c(0xf0f2f5),
                    border: c(0xe0e0e0),
                    border_strong: c(0xc6c8cc),
                    border_faint: c(0xebebeb),
                    text: c(0x202124),
                    text_dim: c(0x5f6368),
                    text_faint: c(0x9aa0a6),
                    pill_bg: ca(0x1a1a1a, 0.04),
                    pill_border: c(0xe0e0e0),
                    track: c(0xe0e0e0),
                    edge: ca(0x1a1a1a, 0.24),
                    well,
                    editor_bg: well,
                    tree_row: ink,
                    tree_icon: c(0x9aa0a6),
                    ok,
                    ok_soft,
                    warn,
                    warn_soft,
                    err,
                    err_soft,
                    info,
                    info_soft,
                    danger,
                    syn_kw: c(0x9a3fb0),
                    syn_str: c(0x388238),
                    syn_num: c(0xa0661a),
                    syn_comment: c(0x737983),
                    syn_fn: c(0x2360c0),
                    syn_type: c(0x9a6a0a),
                    syn_prop: c(0x1d7f8a),
                    active_line: ca(0x7f7f7f, 0.06),
                }
            }
        }
    }

    /// Apply a user accent (`#rrggbb`): soft at 0.16, line at 0.45 (`studio-main.tsx:214-222`).
    pub fn with_accent(mut self, hex: &str) -> Palette {
        if let Some(v) = parse_hex(hex) {
            self.accent = c(v);
            self.accent_soft = ca(v, 0.16);
            self.accent_line = ca(v, 0.45);
        }
        self
    }

    /// Text drawn on an `accent` fill (primary buttons, the toggle knob).
    pub fn on_accent(&self) -> Rgba {
        // Ink is light in dark mode and dark in light mode; a custom accent is judged by
        // its luminance so the label always reads.
        let lum = 0.2126 * self.accent.r + 0.7152 * self.accent.g + 0.0722 * self.accent.b;
        if lum > 0.5 {
            c(0x111216)
        } else {
            c(0xf7f8fa)
        }
    }

    /// `--shadow`: floating menus, palettes, popovers.
    pub fn shadow(&self) -> Vec<BoxShadow> {
        match self.kind {
            ThemeKind::Dark | ThemeKind::Graphite => vec![
                BoxShadow {
                    inset: false,
                    color: ca(0x000000, 0.34).into(),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                },
                BoxShadow {
                    inset: false,
                    color: ca(0x000000, 0.36).into(),
                    offset: point(px(0.), px(10.)),
                    blur_radius: px(28.),
                    spread_radius: px(0.),
                },
            ],
            ThemeKind::Light => vec![
                BoxShadow {
                    inset: false,
                    color: ca(0x14161c, 0.07).into(),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                },
                BoxShadow {
                    inset: false,
                    color: ca(0x14161c, 0.12).into(),
                    offset: point(px(0.), px(10.)),
                    blur_radius: px(28.),
                    spread_radius: px(0.),
                },
            ],
        }
    }

    /// `--shadow-sm`: buttons, small cards.
    pub fn shadow_sm(&self) -> Vec<BoxShadow> {
        let color = match self.kind {
            ThemeKind::Dark | ThemeKind::Graphite => ca(0x000000, 0.30),
            ThemeKind::Light => ca(0x14161c, 0.06),
        };
        vec![BoxShadow {
                    inset: false,
            color: color.into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
        }]
    }
}

fn parse_hex(s: &str) -> Option<u32> {
    let s = s.trim().trim_start_matches('#');
    (s.len() == 6)
        .then(|| u32::from_str_radix(s, 16).ok())
        .flatten()
}

/// App-wide theme selection, readable from any entity via `current_palette(cx)`.
pub struct ThemeGlobal {
    pub kind: ThemeKind,
    pub accent: Option<String>,
}
impl gpui::Global for ThemeGlobal {}

pub struct HostPalette(pub Palette);
impl gpui::Global for HostPalette {}

pub fn current_palette(cx: &gpui::App) -> Palette {
    if let Some(host) = cx.try_global::<HostPalette>() { return host.0; }
    match cx.try_global::<ThemeGlobal>() {
        Some(g) => {
            let p = Palette::for_theme(g.kind);
            match &g.accent {
                Some(hex) => p.with_accent(hex),
                None => p,
            }
        }
        None => Palette::for_theme(ThemeKind::Dark),
    }
}

// ---------------------------------------------------------------- fonts

/// The system UI face of each OS (Electron resolved `--font-ui` to Segoe UI everywhere,
/// which only exists on Windows).
pub const UI_FONT: &str = if cfg!(target_os = "windows") {
    "Segoe UI"
} else if cfg!(target_os = "macos") {
    ".SystemUIFont"
} else {
    "Noto Sans"
};

/// Editor / terminal face, and the face of every identifier in the chrome (file names,
/// tab titles, the project name, legends), until the OFL fonts (JetBrains Mono, Cascadia
/// Code, Fira Code, IBM Plex Mono) are bundled as TTF: the platform mono.
pub const MONO_FONT: &str = if cfg!(target_os = "windows") {
    // Ships with Windows Terminal (inbox on Windows 11) and carries the powerline
    // glyphs (U+E0A0..E0D4) the prompt designer uses; Consolas has none of them.
    "Cascadia Mono"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "DejaVu Sans Mono"
};

// ---------------------------------------------------------------- UI scale (Ctrl +/- / 0)

thread_local! {
    static UI_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// Current UI scale factor (0.75 ..= 2.0, 0.05 steps).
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
/// Ctrl +/- rescales the whole window (the Electron zoom effect).
#[inline]
pub fn sp(v: f32) -> gpui::Pixels {
    gpui::px(v * ui_scale())
}

// ---------------------------------------------------------------- terminal palettes

/// The 16 ANSI colours per theme: dark uses xterm.js's stock set (what the Electron
/// terminal draws), light the `LIGHT_ANSI` table from `terminal-pane.tsx`.
pub fn ansi_palette(kind: ThemeKind) -> [Rgba; 16] {
    match kind {
        ThemeKind::Dark | ThemeKind::Graphite => [
            c(0x000000),
            c(0xcd3131),
            c(0x0dbc79),
            c(0xe5e510),
            c(0x2472c8),
            c(0xbc3fbc),
            c(0x11a8cd),
            c(0xe5e5e5),
            c(0x666666),
            c(0xf14c4c),
            c(0x23d18b),
            c(0xf5f543),
            c(0x3b8eea),
            c(0xd670d6),
            c(0x29b8db),
            c(0xe5e5e5),
        ],
        ThemeKind::Light => [
            c(0x16213a),
            c(0xc4342b),
            c(0x1a7f37),
            c(0x8a5a00),
            c(0x1263e2),
            c(0x8250df),
            c(0x067b83),
            c(0x5d6b82),
            c(0x57606a),
            c(0xd1242f),
            c(0x1f883d),
            c(0x6f4a00),
            c(0x0969da),
            c(0x8250df),
            c(0x0a7078),
            c(0x24292f),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(v: Rgba) -> f32 {
        let lin = |x: f32| {
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(v.r) + 0.7152 * lin(v.g) + 0.0722 * lin(v.b)
    }

    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn ink_accent_and_custom_accent() {
        let d = Palette::for_theme(ThemeKind::Dark);
        assert_eq!((d.accent.r * 255.0).round() as u32, 0xe2);
        assert!((d.accent_soft.a - 0.10).abs() < 1e-6);
        assert!(
            luminance(d.on_accent()) < 0.5,
            "dark ink is light, so its label is dark"
        );
        let l = Palette::for_theme(ThemeKind::Light);
        assert_eq!((l.accent.r * 255.0).round() as u32, 0x1a);
        assert!(luminance(l.on_accent()) > 0.5);
        let custom = d.with_accent("#ff0000");
        assert!((custom.accent.r - 1.0).abs() < 1e-6 && (custom.accent_soft.a - 0.16).abs() < 1e-6);
        assert!(
            luminance(custom.on_accent()) > 0.5,
            "a dark custom accent gets a light label"
        );
    }

    #[test]
    fn three_tones_and_readable_text() {
        for kind in [ThemeKind::Dark, ThemeKind::Graphite, ThemeKind::Light] {
            let p = Palette::for_theme(kind);
            // frame, bezel and well are three distinct tones
            assert!(luminance(p.bg_deep) != luminance(p.surface));
            assert!(luminance(p.well) != luminance(p.surface));
            for background in [p.bg_deep, p.surface, p.surface_2, p.surface_3, p.well] {
                for foreground in [p.text, p.text_dim, p.accent] {
                    assert!(
                        contrast(foreground, background) >= 4.5,
                        "unreadable {kind:?} text on {background:?}"
                    );
                }
            }
            for foreground in [
                p.syn_kw,
                p.syn_str,
                p.syn_num,
                p.syn_comment,
                p.syn_fn,
                p.syn_type,
                p.syn_prop,
            ] {
                assert!(
                    contrast(foreground, p.well) >= 4.0,
                    "unreadable {kind:?} source colour {foreground:?}"
                );
            }
        }
    }

    #[test]
    fn scale_clamps_and_rounds() {
        assert!((set_ui_scale(1.234) - 1.25).abs() < 1e-6);
        assert!((set_ui_scale(9.0) - 2.0).abs() < 1e-6);
        set_ui_scale(1.0);
    }
}
