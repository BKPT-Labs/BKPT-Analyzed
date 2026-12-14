// SPDX-License-Identifier: GPL-3.0-or-later
//! Compile-time embedded assets (icons + banner). gpui resolves `svg().path("va/icons/x.svg")`
//! and `img("va/banner_dark.svg")` through this AssetSource, so the exe is self-contained.
//!
//! Every path carries the `va/` namespace. gpui takes one AssetSource per
//! application, so a host that embeds these views chains this source behind its
//! own; the prefix keeps ViewAlyzer's Lucide-style icon names (`check`,
//! `chevron-down`, `search`, ...) from shadowing the same names in the host's or
//! a widget kit's icon set.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

/// Namespace every ViewAlyzer asset path starts with.
pub const PREFIX: &str = "va/";

pub struct Assets;

macro_rules! asset_table {
    ($($path:literal),* $(,)?) => {
        const TABLE: &[(&str, &[u8])] = &[ $( (concat!("va/", $path), include_bytes!(concat!("./", $path))), )* ];
    };
}

asset_table!(
    "banner_dark.svg",
    "banner_light.svg",
    "icons/area-chart.svg",
    "icons/arrow-down-to-line.svg",
    "icons/bar.svg",
    "icons/braces.svg",
    "icons/check.svg",
    "icons/chevron-down.svg",
    "icons/chevron-right.svg",
    "icons/chip.svg",
    "icons/code.svg",
    "icons/copy.svg",
    "icons/cpu.svg",
    "icons/download.svg",
    "icons/fingerprint.svg",
    "icons/grip.svg",
    "icons/hwtrace.svg",
    "icons/info.svg",
    "icons/key.svg",
    "icons/layout.svg",
    "icons/log.svg",
    "icons/minus.svg",
    "icons/network.svg",
    "icons/normalize.svg",
    "icons/overview.svg",
    "icons/panel.svg",
    "icons/pause.svg",
    "icons/pencil.svg",
    "icons/play.svg",
    "icons/plug.svg",
    "icons/plus.svg",
    "icons/radio.svg",
    "icons/save.svg",
    "icons/search.svg",
    "icons/settings.svg",
    "icons/sigma.svg",
    "icons/sliders.svg",
    "icons/stopwatch.svg",
    "icons/table.svg",
    "icons/theme.svg",
    "icons/timeline.svg",
    "icons/trace.svg",
    "icons/trash.svg",
    "icons/workflow.svg",
    "icons/wrench.svg",
    "icons/x.svg",
    "icons/stairs.svg",
    "icons/activity.svg",
    "icons/maximize.svg",
    "icons/eye.svg",
    "icons/eye-off.svg",
    "icons/skip-back.svg",
    "icons/play-reverse.svg",
    "icons/repeat.svg",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ring_glyph(path) {
            return Ok(Some(Cow::Owned(bytes)));
        }
        Ok(TABLE
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, b)| Cow::Borrowed(*b)))
    }
    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(TABLE
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect())
    }
}

/// Path prefix of the generated ring captions: `va/map-ring-glyph/<code point>`.
pub(crate) const RING_GLYPH_PREFIX: &str = "va/map-ring-glyph/";

/// The asset path the runtime map draws the ring caption `ch` from.
pub fn ring_glyph_path(ch: char) -> String {
    format!("{RING_GLYPH_PREFIX}{}", ch as u32)
}

/// Small, fixed alphabet for GPU-cached, rotatable ring captions. No user text
/// is interpreted as SVG and no font files are bundled with the application.
pub fn ring_glyph(path: &str) -> Option<Vec<u8>> {
    let code: u32 = path.strip_prefix(RING_GLYPH_PREFIX)?.parse().ok()?;
    let ch = char::from_u32(code)?;
    if !ch.is_ascii_uppercase() && ch != '/' {
        return None;
    }
    Some(ring_glyph_svg(ch))
}

fn ring_glyph_svg(ch: char) -> Vec<u8> {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48"><text x="24" y="24" text-anchor="middle" dominant-baseline="central" font-family="Consolas, Menlo, DejaVu Sans Mono, monospace" font-size="32" font-weight="500" fill="white">{ch}</text></svg>"#).into_bytes()
}

/// GPUI's SVG text resolver discovers system fonts on first use. Do that once
/// in the map's background worker, never from an animation/paint callback.
pub fn prepare_ring_glyphs(prepare: impl FnOnce(Vec<u8>)) {
    static READY: std::sync::Once = std::sync::Once::new();
    READY.call_once(|| prepare(ring_glyph_svg('A')));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_glyph_paths_resolve_through_the_namespace() {
        // The map requests captions by `ring_glyph_path`; the asset source must
        // serve exactly those paths, and nothing outside the namespace.
        let path = ring_glyph_path('A');
        assert!(path.starts_with(PREFIX));
        let bytes = Assets.load(&path).unwrap().expect("ring glyph path is served");
        assert_eq!(&*bytes, ring_glyph_svg('A').as_slice());
        assert!(ring_glyph("map-ring-glyph/65").is_none());
        assert!(ring_glyph(&ring_glyph_path('a')).is_none());
        prepare_ring_glyphs(|bytes| assert!(!bytes.is_empty()));
    }
}

/// All embedded icon names (file stem under assets/icons).
#[allow(dead_code)]
pub const ICON_NAMES: &[&str] = &[
    "arrow-down-to-line",
    "bar",
    "braces",
    "check",
    "chevron-down",
    "chevron-right",
    "chip",
    "code",
    "copy",
    "cpu",
    "download",
    "fingerprint",
    "grip",
    "hwtrace",
    "info",
    "key",
    "layout",
    "log",
    "minus",
    "network",
    "overview",
    "panel",
    "pause",
    "play",
    "play-reverse",
    "plug",
    "plus",
    "radio",
    "repeat",
    "save",
    "settings",
    "sigma",
    "skip-back",
    "sliders",
    "stopwatch",
    "table",
    "theme",
    "timeline",
    "trace",
    "trash",
    "workflow",
    "wrench",
    "x",
];
