// SPDX-License-Identifier: GPL-3.0-or-later
use gpui::{prelude::*, *};
pub struct TabGhost {
    pub title: SharedString,
    pub icon: &'static str,
    pub palette: crate::theme::Palette,
}

impl TabGhost {
    pub fn new(title: SharedString, icon: &'static str, palette: crate::theme::Palette) -> Self {
        Self {
            title,
            icon,
            palette,
        }
    }
}

impl Render for TabGhost {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = cx;
        crate::icon::drag_label(self.title.clone(), self.icon, self.palette, "Segoe UI")
    }
}
