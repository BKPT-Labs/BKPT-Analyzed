// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared outer frame for major application regions; tiled views stay flush inside.
use crate::theme::{sp, Palette, R_LG};
use gpui::{prelude::*, *};

pub fn region(p: &Palette) -> Div {
    div()
        .rounded(sp(R_LG))
        .border_1()
        .border_color(p.border)
        .bg(p.well)
        .overflow_hidden()
}

pub fn rounded_content(content: impl IntoElement, radius: Pixels, backdrop: Rgba) -> Div {
    div().relative().flex().flex_1().size_full().min_w_0().min_h_0()
        .child(content)
        .when(radius > px(0.), |frame| frame.child(
            canvas(|_, _, _| {}, move |bounds, _, window, _| {
                // GPUI masks descendants to a rectangle. Cover only the four
                // small corners, after cached children and before neighbouring panes.
                let radius = radius.min(bounds.size.width / 2.).min(bounds.size.height / 2.);
                if radius <= px(0.) { return; }
                for (corner, horizontal, vertical) in [
                    (bounds.origin, 1., 1.),
                    (bounds.top_right(), -1., 1.),
                    (bounds.bottom_right(), -1., -1.),
                    (bounds.bottom_left(), 1., -1.),
                ] {
                    let at = |x: f32, y: f32| corner + point(radius * (x * horizontal), radius * (y * vertical));
                    let mut path = PathBuilder::fill();
                    path.move_to(at(0., 0.));
                    path.line_to(at(1., 0.));
                    path.cubic_bezier_to(at(0., 1.), at(0.44771525, 0.), at(0., 0.44771525));
                    path.close();
                    match path.build() {
                        Ok(path) => window.paint_path(path, backdrop),
                        Err(error) => eprintln!("Could not paint pane corner: {error}"),
                    }
                }
            }).absolute().inset_0().size_full(),
        ))
}
