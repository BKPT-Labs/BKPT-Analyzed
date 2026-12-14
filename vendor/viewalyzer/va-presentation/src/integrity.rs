// SPDX-License-Identifier: GPL-3.0-or-later
use gpui::*;
use crate::theme::{alpha, sp, Palette};
type Ns = i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    Corruption,
    Loss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marker {
    pub t: Ns,
    pub kind: MarkerKind,
    pub count: u64,
}

pub fn marker_color(kind: MarkerKind, p: &Palette) -> Rgba {
    match kind {
        MarkerKind::Corruption => p.accent_red,
        MarkerKind::Loss => p.accent_amber,
    }
}

/// Paint vertical recovery markers. They identify the first trustworthy time
/// after an integrity incident; no timestamp is fabricated for corrupt bytes.
pub fn paint_markers(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    p: &Palette,
    t0: Ns,
    t1: Ns,
    markers: &[Marker],
    labels: bool,
) {
    if markers.is_empty() {
        return;
    }
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w < 2.0 || h < 2.0 {
        return;
    }
    let dur = (t1 - t0).max(1) as f64;
    let visible = markers.iter().filter(|m| m.t >= t0 && m.t <= t1).count();
    let can_label = labels && visible <= 32;
    let mut last_x = [f32::NEG_INFINITY; 2];
    let mut last_label_right = [f32::NEG_INFINITY; 2];

    for marker in markers.iter().filter(|m| m.t >= t0 && m.t <= t1) {
        let ki = usize::from(marker.kind == MarkerKind::Loss);
        let base_x = x0 + ((marker.t - t0) as f64 / dur * w as f64) as f32;
        // Corruption and loss can recover on the same event. Give each its own
        // hairline so neither colour hides the other.
        let x = (base_x + if ki == 0 { -1.5 } else { 1.5 }).clamp(x0, x0 + w);
        if x - last_x[ki] < 1.5 {
            continue;
        }
        last_x[ki] = x;
        let color = marker_color(marker.kind, p);
        window.paint_quad(fill(
            Bounds::new(point(px(x - 2.0), px(y0)), size(px(4.0), px(h))),
            alpha(color, 0.16),
        ));
        window.paint_quad(fill(
            Bounds::new(point(px(x), px(y0)), size(px(1.5), px(h))),
            alpha(color, 0.96),
        ));
        window.paint_quad(fill(
            Bounds::new(point(px(x - 3.0), px(y0)), size(px(7.0), sp(3.0))),
            color,
        ));

        if can_label {
            let text = match marker.kind {
                MarkerKind::Corruption => format!("C:{}", marker.count),
                MarkerKind::Loss => format!("L:{}", marker.count),
            };
            let estimate = text.len() as f32 * 4.8 * crate::theme::ui_scale();
            if x >= last_label_right[ki] + 6.0 * crate::theme::ui_scale() && x + estimate <= x0 + w
            {
                let y = y0 + (4.0 + ki as f32 * 10.0) * crate::theme::ui_scale();
                crate::paint_text(
                    window,
                    cx,
                    &text,
                    point(px(x + 3.0), px(y)),
                    sp(7.5),
                    color,
                    true,
                );
                last_label_right[ki] = x + estimate;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntegrityHighlightMode {
    #[default]
    Off,
    Both,
    Corruption,
    Loss,
}

impl IntegrityHighlightMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Both,
            Self::Both => Self::Corruption,
            Self::Corruption => Self::Loss,
            Self::Loss => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Both => "Both",
            Self::Corruption => "Corrupt",
            Self::Loss => "Loss",
        }
    }

    pub fn shows_corruption(self) -> bool {
        matches!(self, Self::Both | Self::Corruption)
    }

    pub fn shows_loss(self) -> bool {
        matches!(self, Self::Both | Self::Loss)
    }
}
