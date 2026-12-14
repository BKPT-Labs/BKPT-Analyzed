// SPDX-License-Identifier: GPL-3.0-or-later
//! Bridge from the Studio tokens (`theme::Palette`) to gpui-component's widget theme,
//! so the code editor, menus, dialogs and notifications it draws look like the rest of
//! the app. Applied at boot, on theme toggle and on zoom (font sizes go through `sp()`).

use std::sync::Arc;

use gpui::{App, Hsla, Rgba, Window};
use gpui_component::highlighter::HighlightTheme;
use gpui_component::theme::{Theme, ThemeMode};

use va_gpui_kit::theme::{alpha, mix, sp, Palette, ThemeKind, MONO_FONT, R_LG, R_MD, UI_FONT};

fn h(c: Rgba) -> Hsla {
    c.into()
}

fn hex(c: Rgba) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if c.a >= 0.999 {
        format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b), b(c.a))
    }
}

pub fn apply(p: &Palette, window: Option<&mut Window>, cx: &mut App) {
    let mode = match p.kind {
        ThemeKind::Dark | ThemeKind::Graphite => ThemeMode::Dark,
        ThemeKind::Light => ThemeMode::Light,
    };
    // Reset to the component defaults for the mode, then overwrite with our tokens.
    Theme::change(mode, window, cx);
    let t = Theme::global_mut(cx);
    t.font_family = UI_FONT.into();
    t.font_size = sp(13.0);
    t.mono_font_family = MONO_FONT.into();
    t.mono_font_size = sp(12.5);
    t.radius = sp(R_MD);
    t.radius_lg = sp(R_LG);
    t.shadow = true;

    let transparent = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 0.0,
    };
    let on_accent = p.on_accent();

    t.background = h(p.surface);
    t.foreground = h(p.text);
    t.border = h(p.border);
    t.input = h(p.border);
    t.ring = h(p.accent_line);
    t.muted = h(p.surface_2);
    t.muted_foreground = h(p.text_dim);
    t.accent = h(p.accent_soft);
    t.accent_foreground = h(p.text);
    t.primary = h(p.accent);
    t.primary_foreground = h(on_accent);
    t.primary_hover = h(mix(p.accent, p.surface, 0.86));
    t.primary_active = h(mix(p.accent, p.surface, 0.72));
    t.secondary = h(p.surface_3);
    t.secondary_foreground = h(p.text);
    t.secondary_hover = h(p.surface_hover);
    t.secondary_active = h(p.surface_hover);
    t.popover = h(p.surface_2);
    t.popover_foreground = h(p.text);
    t.list = h(p.surface);
    t.list_even = h(p.surface);
    t.list_head = h(p.surface_2);
    t.list_hover = h(p.surface_hover);
    t.list_active = h(p.accent_soft);
    t.list_active_border = h(p.accent_line);
    t.selection = h(alpha(p.accent, 0.20));
    t.caret = h(p.accent);
    t.scrollbar = transparent;
    t.scrollbar_thumb = h(p.border_strong);
    t.scrollbar_thumb_hover = h(p.text_faint);
    t.title_bar = h(p.bg_deep);
    t.title_bar_border = h(p.border);
    t.sidebar = h(p.surface);
    t.sidebar_border = h(p.border);
    t.sidebar_foreground = h(p.text);
    t.sidebar_accent = h(p.accent_soft);
    t.sidebar_accent_foreground = h(p.accent);
    t.sidebar_primary = h(p.accent);
    t.sidebar_primary_foreground = h(on_accent);
    t.tab_bar = transparent;
    t.tab = transparent;
    t.tab_foreground = h(p.text_dim);
    t.tab_active = h(p.well);
    t.tab_active_foreground = h(p.text);
    t.danger = h(p.err);
    t.danger_foreground = h(p.bg);
    t.danger_hover = h(mix(p.err, p.text, 0.88));
    t.danger_active = h(mix(p.err, p.bg, 0.85));
    t.warning = h(p.warn);
    t.warning_foreground = h(p.bg);
    t.success = h(p.ok);
    t.success_foreground = h(p.bg);
    t.info = h(p.info);
    t.info_foreground = h(p.bg);
    t.link = h(p.accent);
    t.link_hover = h(mix(p.accent, p.text, 0.8));
    t.link_active = h(p.accent);
    t.drag_border = h(p.accent);
    t.drop_target = h(p.accent_soft);
    t.overlay = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 0.35,
    };
    t.window_border = h(p.border);
    t.tiles = h(p.bg);

    match build_highlight(p) {
        Ok(theme) => t.highlight_theme = Arc::new(theme),
        Err(e) => log::warn!("syntax theme not applied: {e}"),
    }
}

/// The editor's syntax colours, in gpui-component's (Zed-compatible) highlight JSON.
fn build_highlight(p: &Palette) -> Result<HighlightTheme, serde_json::Error> {
    use serde_json::{Map, Value};
    let dark = p.kind != ThemeKind::Light;
    let syntax: &[(&str, Rgba)] = &[
        ("keyword", p.syn_kw),
        ("preproc", p.syn_kw),
        ("punctuation.special", p.syn_kw),
        ("operator", p.text_dim),
        ("punctuation", p.text_dim),
        ("punctuation.bracket", p.text_dim),
        ("punctuation.delimiter", p.text_dim),
        ("string", p.syn_str),
        ("string.special", p.syn_str),
        ("string.regex", p.syn_str),
        ("string.escape", p.syn_prop),
        ("number", p.syn_num),
        ("boolean", p.syn_num),
        ("constant", p.syn_num),
        ("variable.special", p.syn_num),
        ("comment", p.syn_comment),
        ("comment.doc", p.syn_comment),
        ("function", p.syn_fn),
        ("constructor", p.syn_fn),
        ("title", p.syn_fn),
        ("type", p.syn_type),
        ("enum", p.syn_type),
        ("variant", p.syn_type),
        ("label", p.syn_type),
        ("property", p.syn_prop),
        ("attribute", p.syn_prop),
        ("tag", p.syn_prop),
        ("variable", p.text),
        ("emphasis", p.text),
        ("link_uri", p.accent),
        ("link_text", p.accent),
    ];
    let mut syn = Map::new();
    for (name, c) in syntax {
        let mut st = Map::new();
        st.insert("color".into(), Value::String(hex(*c)));
        syn.insert((*name).into(), Value::Object(st));
    }
    let mut style = Map::new();
    for (k, c) in [
        ("editor.foreground", p.text),
        ("editor.background", p.editor_bg),
        ("editor.active_line.background", p.active_line),
        ("editor.line_number", p.text_faint),
        ("editor.active_line_number", p.text_dim),
        ("warning", p.warn),
        ("hint", p.text_faint),
        ("modified", p.warn),
    ] {
        style.insert(k.into(), Value::String(hex(c)));
    }
    style.insert("syntax".into(), Value::Object(syn));
    let mut root = Map::new();
    root.insert(
        "name".into(),
        Value::String(if dark { "bkpt-dark" } else { "bkpt-light" }.into()),
    );
    root.insert(
        "appearance".into(),
        Value::String(if dark { "dark" } else { "light" }.into()),
    );
    root.insert("style".into(), Value::Object(style));
    serde_json::from_value(Value::Object(root))
}
