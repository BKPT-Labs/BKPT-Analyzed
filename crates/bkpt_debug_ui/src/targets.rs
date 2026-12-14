// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_debug_model::config::SessionConfig;
use gpui::{prelude::*, *};
use va_gpui_kit::theme::{sp, Palette};

#[derive(Clone, Debug, Default)]
pub enum ConfigurationState {
    #[default]
    NotConfigured,
    Loading,
    Configured(SessionConfig),
    Invalid(String),
}

impl ConfigurationState {
    pub fn summary(&self) -> String {
        match self {
            Self::NotConfigured => "No debug session configured".into(),
            Self::Loading => "Loading debug configuration...".into(),
            Self::Configured(config) => format!(
                "{} cores / {} images configured — disconnected",
                config.cores.len(),
                config.cores.iter().map(|c| c.images.len()).sum::<usize>()
            ),
            Self::Invalid(reason) => format!("Debug configuration: {reason}"),
        }
    }
}

pub fn render(configuration: &ConfigurationState, p: &Palette) -> AnyElement {
    let mut body = div()
        .id("debug-targets")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .p(sp(10.))
        .gap(sp(8.))
        .bg(p.well)
        .text_size(sp(11.5));
    let ConfigurationState::Configured(config) = configuration else {
        return body
            .text_color(p.text_dim)
            .child(configuration.summary())
            .into_any_element();
    };
    body = body.child(
        div()
            .text_color(p.text_dim)
            .child("Configured targets · disconnected"),
    );
    for core in &config.cores {
        let mut row = div().flex().flex_col().gap(sp(4.)).child(
            div()
                .text_color(p.text)
                .child(format!("{} ({})", core.label, core.role.0)),
        );
        for image in &core.images {
            row = row.child(
                div()
                    .pl(sp(12.))
                    .text_color(p.text_dim)
                    .child(format!(
                        "{}{}",
                        image.id.0,
                        if image.id == core.primary_image {
                            " · primary"
                        } else {
                            ""
                        }
                    ))
                    .child(div().text_size(sp(10.5)).child(image.elf.clone())),
            );
        }
        body = body.child(row);
    }
    body.into_any_element()
}
