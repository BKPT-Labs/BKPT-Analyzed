// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
pub(super) fn section(title: &str, description: &str, cx: &App) -> Div {
    let p = current_palette(cx);
    div()
        .flex()
        .flex_col()
        .gap(sp(10.))
        .p(sp(14.))
        .mb(sp(4.))
        .border_1()
        .border_color(p.border)
        .rounded(sp(4.))
        .bg(p.surface)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(sp(13.))
                .child(title.to_owned()),
        )
        .when(!description.is_empty(), |card| {
            card.child(div().text_color(p.text_dim).child(description.to_owned()))
        })
}

pub(super) fn compiler_family(path: &Path) -> Option<(String, String)> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let profiles = native::PROFILES.as_ref().ok()?;
    profiles["compilerFamilies"]
        .as_array()?
        .iter()
        .find(|family| {
            family["prefixes"].as_array().is_some_and(|prefixes| {
                prefixes.iter().any(|prefix| {
                    prefix
                        .as_str()
                        .is_some_and(|prefix| name.starts_with(prefix))
                })
            })
        })
        .and_then(|family| {
            Some((
                family["architecture"].as_str()?.into(),
                family["label"].as_str()?.into(),
            ))
        })
}
