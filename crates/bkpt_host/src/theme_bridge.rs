// SPDX-License-Identifier: GPL-3.0-or-later

use gpui::{App, Window};
use settings::Settings;
use theme_settings::ThemeSettings;
use theme::{ActiveTheme, Appearance, GlobalTheme};
use va_gpui_kit::theme::{HostPalette, Palette, ThemeKind, alpha};

pub fn init(cx: &mut App) {
    apply(cx);
    cx.observe_global::<GlobalTheme>(|cx| apply(cx)).detach();
}

pub(super) fn sync_scale(window: &mut Window, cx: &mut App) {
    let settings = ThemeSettings::get_global(cx);
    // The UI size already includes workbench zoom. Only an independent
    // editor adjustment should contribute another factor to the BKPT scale.
    let scale = zoom_scale(settings.ui_font_size(cx).into(),
        settings.unzoomed_buffer_font_size(cx).into(),
        settings.buffer_font_size_settings().into());
    let previous = va_gpui_kit::theme::ui_scale();
    let applied = va_gpui_kit::theme::set_ui_scale(scale);
    va_presentation::theme::set_ui_scale(applied);
    if previous != applied {
        let palette = va_gpui_kit::theme::current_palette(cx);
        bkpt_debug_ui::component_theme::apply(&palette, Some(window), cx);
    }
}

fn zoom_scale(ui: f32, buffer: f32, configured_buffer: f32) -> f32 {
    // Retain the user's configured editor font as the unzoomed buffer baseline.
    (ui / 16.) * (buffer / configured_buffer.max(1.))
}

#[cfg(test)]
mod tests {
    use super::zoom_scale;

    #[gpui::test]
    fn zoom_is_bounded_and_resets_independently(cx: &mut gpui::TestAppContext) {
        use theme_settings::WorkbenchZoom;
        cx.update(|cx| {
            assert_eq!(WorkbenchZoom::factor(cx), 1.0);
            WorkbenchZoom::step(cx, 1);
            let ui = 16. * WorkbenchZoom::factor(cx);
            assert_eq!(zoom_scale(ui, 20., 20.), 1.05);
            WorkbenchZoom::step(cx, i8::MAX);
            assert_eq!(WorkbenchZoom::factor(cx), 2.0);
            WorkbenchZoom::step(cx, i8::MIN);
            assert_eq!(WorkbenchZoom::factor(cx), 0.75);
            WorkbenchZoom::step(cx, 0);
            assert_eq!(zoom_scale(16. * WorkbenchZoom::factor(cx), 25., 20.), 1.25);
        });
    }

    #[test]
    fn debugger_tracks_buffer_and_ui_zoom_with_a_configured_editor_font() {
        assert_eq!(zoom_scale(16., 20., 20.), 1.);
        assert_eq!(zoom_scale(16., 25., 20.), 1.25);
        assert_eq!(zoom_scale(20., 20., 20.), 1.25);
        assert_eq!(zoom_scale(16., 15., 20.), 0.75);
    }
}

fn apply(cx: &mut App) {
    let theme = cx.theme();
    let colors = theme.colors();
    let status = theme.status();
    let mut palette = Palette::for_theme(if theme.appearance() == Appearance::Light {
        ThemeKind::Light
    } else {
        ThemeKind::Dark
    });
    palette.accent = colors.text_accent.into();
    palette.accent_soft = colors.element_selected.into();
    palette.accent_line = colors.border_focused.into();
    palette.bg = colors.background.into();
    palette.bg_deep = colors.title_bar_background.into();
    palette.surface = colors.panel_background.into();
    palette.surface_2 = colors.tab_bar_background.into();
    palette.surface_3 = colors.element_background.into();
    palette.surface_hover = colors.element_hover.into();
    palette.node = palette.surface;
    palette.node_head = palette.surface_2;
    palette.border = colors.border.into();
    palette.border_strong = colors.border_focused.into();
    palette.border_faint = colors.border_variant.into();
    palette.text = colors.text.into();
    palette.text_dim = colors.text_muted.into();
    palette.text_faint = colors.text_disabled.into();
    palette.bg_grid = alpha(palette.text, 0.025);
    palette.pill_bg = colors.element_background.into();
    palette.pill_border = palette.border;
    palette.track = palette.border;
    palette.edge = alpha(palette.text, 0.18);
    palette.well = colors.editor_background.into();
    palette.editor_bg = palette.well;
    palette.tree_row = palette.text;
    palette.tree_icon = colors.icon_muted.into();
    palette.ok = status.success.into();
    palette.ok_soft = status.success_background.into();
    palette.warn = status.warning.into();
    palette.warn_soft = status.warning_background.into();
    palette.err = status.error.into();
    palette.err_soft = status.error_background.into();
    palette.info = status.info.into();
    palette.info_soft = status.info_background.into();
    palette.danger = status.error.into();
    palette.active_line = colors.editor_active_line_background.into();
    for (name, color) in [
        ("keyword", &mut palette.syn_kw),
        ("string", &mut palette.syn_str),
        ("number", &mut palette.syn_num),
        ("comment", &mut palette.syn_comment),
        ("function", &mut palette.syn_fn),
        ("type", &mut palette.syn_type),
        ("property", &mut palette.syn_prop),
    ] {
        if let Some(style) = theme.syntax().style_for_name(name) {
            if let Some(foreground) = style.color {
                *color = foreground.into();
            }
        }
    }
    cx.set_global(va_presentation::theme::Palette {
        app_background: palette.bg, sidebar_bg: palette.surface, sidebar_border: palette.border,
        pane_bg: palette.well, pane_border: palette.border, pane_header_bg: palette.surface_2,
        card_bg: palette.surface_3, card_border: palette.border, card_active_bg: palette.accent_soft,
        card_active_border: palette.accent_line, text_primary: palette.text,
        text_secondary: palette.text_dim, text_muted: palette.text_faint, text_title: palette.text,
        accent_blue: palette.accent, accent_green: palette.ok, accent_red: palette.err,
        accent_amber: palette.warn, accent_purple: palette.syn_kw, divider: palette.border,
        input_bg: palette.well, input_border: palette.border, toggle_off: palette.track,
        toggle_thumb: palette.text, glass_bg: palette.surface_3, glass_border: palette.border,
    });
    cx.set_global(HostPalette(palette));
    bkpt_debug_ui::component_theme::apply(&palette, None, cx);
    cx.refresh_windows();
}
