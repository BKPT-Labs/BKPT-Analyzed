// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugWorkspace, PanelKind, workspace::button};
use bkpt_debug_runtime::TargetSupport as Support;
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use va_gpui_kit::theme::{MONO_FONT, Palette, sp};

fn clock_label(hz: u32, unset: &str) -> String {
    if hz == 0 {
        unset.into()
    } else {
        format!("{} MHz", f64::from(hz) / 1_000_000.)
    }
}

impl DebugWorkspace {
    pub(crate) fn target_discovery(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(scan) = &self.live.snapshot.scan else {
            return div().into_any_element();
        };
        let Some(setup) = self.live.setup.as_ref().filter(|setup| {
            scan.probe.kind == setup.local.hardware.probe_kind
                && scan.probe.serial == setup.local.hardware.serial
        }) else {
            return div()
                .text_color(p.warn)
                .child("Scan the selected probe to see its device details.")
                .into_any_element();
        };
        let Some(summary) = self
            .live
            .snapshot
            .target_summary(Some(setup), self.live.single_core.as_ref())
        else {
            return div().into_any_element();
        };
        let mut body = div()
            .flex()
            .flex_col()
            .gap(sp(7.))
            .border_t_1()
            .border_color(p.border)
            .pt(sp(8.));
        if self.live.snapshot.scan_restored {
            body = body.child(div().text_color(p.text_dim).child(
                "Saved discovery for this probe and target. Scan again after changing the connected hardware or its security configuration."
            ));
        }
        body = body.child(div().child(format!(
            "{} {} · {} core access path{}",
            if scan.probe.kind == "jlink" { "J-Link" } else { &scan.probe.kind },
            scan.probe.serial,
            summary.cores.len(),
            if summary.cores.len() == 1 { "" } else { "s" }
        )));
        if let Some(profile) = &scan.debug_profile {
            body = body.child(div().child(profile.label.clone()));
        }
        for core in &summary.cores {
            let status = scan
                .attach_candidates
                .iter()
                .find(|candidate| candidate.core_id == core.id);
            let availability = match status {
                _ if setup.uses_jlink_library() => "SEGGER selects the debug CPU",
                Some(candidate) if candidate.available => "Identified",
                Some(candidate) => candidate
                    .reason
                    .as_deref()
                    .unwrap_or("Unavailable for attachment"),
                None => "Attachment unverified",
            };
            body =
                body.child(div().child(format!("{} · AP{} · {availability}", core.name, core.ap)));
        }
        if !scan.topology.complete_within_bounds {
            body = body.child(div().text_color(p.warn).child(format!(
                "Partial scan of access ports {}–{}",
                scan.topology.ap_start,
                scan.topology.ap_limit.saturating_sub(1)
            )));
        }
        for limitation in summary.limitations {
            body = body.child(div().pl(sp(8.)).text_color(p.warn).child(limitation));
        }
        body = body.child(div().child(format!("On-chip sink: {}", summary.sink)));
        if let Some(limit) = scan.hardware.probe_swo_max_hz {
            body = body.child(div().text_color(p.text_dim).child(format!(
                "Probe SWO receiver up to {}",
                clock_label(limit, "unreported")
            )));
        }
        for core in &setup.session.cores {
            let clocks = self.trace_settings(&core.role);
            let resolved = bkpt_debug_runtime::trace_setup(&clocks, setup, Some(scan), &core.role);
            let swo = match &resolved {
                Ok(value) if clocks.swo_hz == 0 => {
                    format!("auto ({})", clock_label(value.swo_hz, "unset"))
                }
                _ => clock_label(clocks.swo_hz, "auto"),
            };
            body = body.child(div().text_color(p.text_dim).child(format!(
                "{} configured clocks · Core {} · SWO {swo}",
                core.label,
                clock_label(clocks.cpu_hz, "unset")
            )));
            if let Err(reason) = resolved {
                body = body.child(div().pl(sp(8.)).text_color(p.text_dim).child(reason));
            }
        }
        body = body.child(
            button("target-trace-setup", "Trace clocks & resources", p).on_click(
                cx.listener(|this, _, _, cx| this.reveal_panel(PanelKind::HardwareTrace, cx)),
            ),
        );
        let open = self.live.discovery_expanded.contains("access-ports");
        body = body.child(
            button(
                "discovery-aps",
                format!(
                    "{} Access ports {}–{}{}",
                    if open { "▾" } else { "▸" },
                    scan.topology.ap_start,
                    scan.topology.ap_limit.saturating_sub(1),
                    if scan.topology.complete_within_bounds {
                        ""
                    } else {
                        " · incomplete"
                    }
                ),
                p,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if !this.live.discovery_expanded.remove("access-ports") {
                    this.live.discovery_expanded.insert("access-ports".into());
                }
                cx.notify();
            })),
        );
        if open {
            for ap in &scan.topology.access_ports {
                body = body.child(div().font_family(MONO_FONT).text_color(p.text_dim).child(
                    format!(
                        "AP{} · {} · IDR {} · base {} · issues 0x{:X}",
                        ap.ap, ap.state, ap.idr, ap.base, ap.issues
                    ),
                ));
            }
            for (index, table) in scan.topology.tables.iter().enumerate() {
                let component = &table.component;
                let parent = if component.parent_table < 0 {
                    "root".to_owned()
                } else {
                    format!("parent table {}", component.parent_table)
                };
                body = body.child(div().font_family(MONO_FONT).text_color(p.text_dim).child(
                    format!("ROM table {index} · AP{} · {} · {parent} · issues 0x{:X}",
                        component.ap, component.base, table.issues | component.issues),
                ));
            }
        }
        for core in summary.cores {
            let mut card = div()
                .flex()
                .flex_col()
                .gap(sp(5.))
                .pb(sp(8.))
                .border_b_1()
                .border_color(p.border)
                .child(div().child(format!(
                    "{} · AP{} · CPUID {}",
                    core.name,
                    core.ap,
                    core.cpuid.as_deref().unwrap_or("unobserved")
                )))
                .child(div().child(core.capacities));
            for (index, feature) in core.features.into_iter().enumerate() {
                let (mark, color) = match feature.state {
                    Support::Supported => ("✓", p.ok),
                    Support::Unsupported => ("×", p.err),
                    Support::Unknown => ("?", p.text_dim),
                };
                let show_reason = !matches!(feature.state, Support::Supported);
                let reason = feature.reason;
                let tooltip = reason.clone();
                card = card.child(
                    div()
                        .id(SharedString::from(format!(
                            "discovery-feature-{}-{index}",
                            core.id
                        )))
                        .flex()
                        .gap(sp(8.))
                        .when(!show_reason, |row| {
                            row.tooltip(move |w, cx| Tooltip::new(tooltip.clone()).build(w, cx))
                        })
                        .child(div().text_color(color).child(mark))
                        .child(feature.label),
                );
                if show_reason && !reason.is_empty() {
                    card = card.child(div().pl(sp(16.)).text_color(p.text_dim).child(reason));
                }
            }
            card = card.child(div().text_color(p.text_dim).child(core.clock_policy));
            body = body.child(card);
        }
        if let Some(profile) = &scan.debug_profile {
            body = body
                .child(div().text_color(p.text_dim).child(format!(
                    "Reset {} · SWO {}",
                    profile.reset.scope, profile.swo.mode
                )))
                .child(
                    div()
                        .text_color(p.text_faint)
                        .child(profile.swo.reason.clone()),
                );
        }
        body =
            body.child(div().child(format!("{} CoreSight components", summary.components.len())));
        for component in summary.components {
            let key = component.id.clone();
            let expanded = self.live.discovery_expanded.contains(&key);
            body = body.child(
                button(
                    SharedString::from(format!("component-{key}")),
                    format!(
                        "{} {} · AP{} · {}",
                        if expanded { "▾" } else { "▸" },
                        component.name,
                        component.ap,
                        component.base
                    ),
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.live.discovery_expanded.remove(&key) {
                        this.live.discovery_expanded.insert(key.clone());
                    }
                    cx.notify();
                })),
            );
            if expanded {
                body = body.child(
                    div()
                        .pl(sp(12.))
                        .font_family(MONO_FONT)
                        .text_color(p.text_dim)
                        .child(component.detail),
                );
            }
        }
        body.into_any_element()
    }
}
