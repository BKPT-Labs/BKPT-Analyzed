// SPDX-License-Identifier: GPL-3.0-or-later

use super::{SystemGraphView, look};
use crate::capability_graph::BundleChanged;
use crate::firmware::{self, CatalogInfo};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    popover::Popover,
};
use std::rc::Rc;
use util::ResultExt as _;
use va_gpui_kit::theme::{current_palette, sp};

struct CatalogsChanged(String);
impl Global for CatalogsChanged {}

pub(super) struct State {
    _changes: [Subscription; 2],
    // Only list installed packs while the menu is open, even for projects
    // without a chip. Normal graph rendering never reads the pack store.
    listing: Option<Task<()>>,
    installed: Option<Result<Rc<[CatalogInfo]>, String>>,
    changing: bool,
}

impl State {
    pub(super) fn watch(cx: &mut Context<SystemGraphView>) -> Self {
        let changes = cx.observe_global::<CatalogsChanged>(|view, cx| {
            // An update can replace the graph without changing its route or
            // target. Leave unrelated selections and layouts intact.
            view.chips = Default::default();
            let route = cx.global::<CatalogsChanged>().0.clone();
            view.renew_catalog(&route);
            if let Some(graph) = &view.silicon {
                graph.update(cx, |graph, cx| graph.refresh_catalog(&route, cx));
            }
            view.refresh_chips(cx);
            if view.catalog_packs.listing.is_some() {
                view.list_catalog_packs(cx);
            }
            cx.notify();
        });
        // What was read stays as long as its catalog has the same content.
        let bundle = cx.observe_global::<BundleChanged>(|view, cx| {
            view.chips.list_anew();
            cx.notify();
        });
        Self {
            _changes: [changes, bundle],
            listing: None,
            installed: None,
            changing: false,
        }
    }
}

enum Change {
    Install(std::path::PathBuf, CatalogInfo, Option<CatalogInfo>),
    Remove(CatalogInfo),
}

impl Change {
    fn prompt(&self) -> (&'static str, String, String) {
        let (action, pack, note) = match self {
            Self::Install(_, pack, previous) => {
                let mut note = String::from("Only install this catalog if you trust its source.");
                if let Some(old) = previous {
                    note.push_str(&format!(" This replaces version {}.", old.version));
                }
                ("Install", pack, note)
            }
            Self::Remove(pack) => (
                "Remove",
                pack,
                "This removes the catalog for all your workspaces on this computer.".into(),
            ),
        };
        let question = format!("{action} {} version {}?", pack.id, pack.version);
        let detail = format!("Targets\n{}\n\n{note}", pack.targets.join(", "));
        (action, question, detail)
    }

    fn apply(self) -> Result<String, String> {
        match self {
            Self::Install(path, pack, previous) => {
                firmware::install_catalog(&path, &pack, previous.as_ref())?;
                Ok(pack.id)
            }
            Self::Remove(pack) => {
                firmware::remove_catalog(&pack)?;
                Ok(pack.id)
            }
        }
    }
}

async fn choose_pack(cx: &mut AsyncWindowContext) -> anyhow::Result<Option<Change>> {
    let paths = cx.update(|_, cx| {
        cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a firmware catalog (.bkptcatalog)".into()),
        })
    })?;
    let Some(path) = paths.await??.and_then(|mut paths| paths.pop()) else {
        return Ok(None);
    };
    cx.background_spawn(async move {
        let pack = firmware::inspect_catalog(&path).map_err(anyhow::Error::msg)?;
        let previous = firmware::installed_catalogs()
            .map_err(anyhow::Error::msg)?
            .into_iter()
            .find(|old| old.id == pack.id);
        Ok(Some(Change::Install(path, pack, previous)))
    })
    .await
}

async fn change_catalog(
    remove: Option<CatalogInfo>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    let change = match remove {
        Some(pack) => Change::Remove(pack),
        None => match choose_pack(cx).await? {
            Some(change) => change,
            None => return Ok(()),
        },
    };
    let (action, question, detail) = change.prompt();
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Warning,
            &question,
            Some(&detail),
            &["Cancel", action],
            cx,
        )
    })?;
    if answer.await? == 1 {
        let id = cx
            .background_spawn(async move { change.apply() })
            .await
            .map_err(anyhow::Error::msg)?;
        // Other workspaces must refresh even if this window closed during I/O.
        AsyncApp::update(cx, |cx| cx.set_global(CatalogsChanged(id)));
    }
    Ok(())
}

impl SystemGraphView {
    fn list_catalog_packs(&mut self, cx: &mut Context<Self>) {
        self.catalog_packs.installed = None;
        self.catalog_packs.listing = Some(cx.spawn(async move |owner, cx| {
            let installed = cx
                .background_spawn(async { firmware::installed_catalogs() })
                .await;
            owner
                .update(cx, |view, cx| {
                    view.catalog_packs.installed = Some(installed.map(Rc::from));
                    cx.notify();
                })
                .log_err();
        }));
    }

    pub(super) fn edit_catalog_packs(
        &mut self,
        remove: Option<CatalogInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.catalog_packs.changing {
            return;
        }
        self.catalog_packs.changing = true;
        cx.notify();
        cx.spawn_in(window, async move |owner, cx| {
            let result = change_catalog(remove, cx).await;
            owner
                .update(cx, |view, cx| {
                    view.catalog_packs.changing = false;
                    cx.notify();
                })
                .log_err();
            if let Err(error) = result {
                let prompt = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        "Could not change firmware catalogs",
                        Some(&format!("{error:#}")),
                        &["OK"],
                        cx,
                    )
                })?;
                prompt.await?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn catalog_packs_menu(&self, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        let opener = owner.clone();
        let changing = self.catalog_packs.changing;
        Popover::new("system-catalogs-popover")
            .anchor(Anchor::TopLeft)
            .on_open_change(move |open, _, cx| {
                opener.update(cx, |view, cx| {
                    if *open {
                        view.list_catalog_packs(cx);
                    } else {
                        view.catalog_packs.listing = None;
                        view.catalog_packs.installed = None;
                    }
                    cx.notify();
                }).log_err();
            })
            .trigger(look::quiet(
                Button::new("system-catalogs")
                    .small()
                    .label(if changing { "Updating catalogs…" } else { "Catalogs" })
                    .debug_selector(|| "system-catalogs".into())
                    .tooltip("Download, install or remove firmware capability catalogs"),
                self.view_radius,
                cx,
            ))
            .content(move |_, window, cx| {
                let palette = current_palette(cx);
                let install = owner.clone();
                let mut menu = div()
                    .id("system-catalogs-list")
                    .w(sp(360.).min((window.viewport_size().width - sp(48.)).max(sp(1.))))
                    .max_h((window.viewport_size().height - sp(64.)).max(sp(1.)))
                    .overflow_y_scroll()
                    .flex().flex_col().gap(sp(8.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Firmware catalogs"))
                    .child(div().whitespace_normal().text_size(sp(12.)).text_color(palette.text_dim)
                        .child("Install a catalog to explore the capabilities and resources of a chip in this workspace."))
                    .child(div().flex().flex_wrap().gap(sp(6.))
                        .child(Button::new("system-catalogs-get")
                            .small().label("Get catalogs")
                            .debug_selector(|| "system-catalogs-get".into())
                            .disabled(true)
                            .tooltip("Catalog downloads are coming to bkptlabs.com"))
                        .child(Button::new("system-catalogs-install")
                            .small().label("Install from file…").disabled(changing)
                            .debug_selector(|| "system-catalogs-install".into())
                            .on_click(move |_, window, cx| {
                                install.update(cx, |view, cx| view.edit_catalog_packs(None, window, cx)).log_err();
                            })));
                let rows = owner.read_with(cx, |view, _| view.catalog_packs.installed.clone()).ok().flatten();
                match rows {
                    None => menu.child("Reading installed catalogs…"),
                    Some(Err(error)) => menu.child(div().text_color(palette.danger).child(error)),
                    Some(Ok(packs)) if packs.is_empty() => menu.child("No catalogs installed"),
                    Some(Ok(packs)) => {
                        for (index, pack) in packs.iter().enumerate() {
                            let remove = owner.clone();
                            let displayed = packs.clone();
                            let selector = format!("system-catalogs-remove-{index}");
                            menu = menu.child(div().flex().items_center().gap(sp(8.))
                                .child(div().flex_1().min_w_0().whitespace_normal()
                                    .child(format!("{} · {}", pack.id, pack.version)))
                                .child(Button::new(("system-catalogs-remove", index))
                                    .xsmall().ghost().label("Remove…").disabled(changing)
                                    .debug_selector(move || selector.clone())
                                    .on_click(move |_, window, cx| {
                                        if let Some(pack) = displayed.get(index) {
                                            remove.update(cx, |view, cx| {
                                                view.edit_catalog_packs(Some(pack.clone()), window, cx);
                                            }).log_err();
                                        }
                                    })));
                        }
                        menu
                    }
                }
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{CatalogInfo, CatalogsChanged, Change, change_catalog};
    use gpui::TestAppContext;

    fn pack(version: &str) -> CatalogInfo {
        serde_json::from_value(serde_json::json!({
            "schema": 1, "id": "lab", "version": version, "targets": ["processor-a", "processor-b"],
            "sha256": "a".repeat(64), "bytes": 1024,
        }))
        .expect("test catalog")
    }

    #[test]
    fn preview_distinguishes_replacement_from_a_first_install() {
        let path = std::path::PathBuf::from("lab.bkptcatalog");
        let first = Change::Install(path.clone(), pack("2.0"), None);
        let (_, title, detail) = first.prompt();
        assert!(title.contains("lab") && title.contains("2.0"));
        assert!(detail.contains("processor-a") && detail.contains("processor-b"));
        assert!(detail.contains("trust its source") && !detail.contains("replaces"));

        let update = Change::Install(path, pack("2.0"), Some(pack("1.0")));
        assert!(update.prompt().2.contains("replaces version 1.0"));
    }

    #[gpui::test]
    async fn cancelling_the_file_picker_does_not_prompt_or_publish(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let task =
            cx.update(|window, cx| window.spawn(cx, async |cx| change_catalog(None, cx).await));
        cx.run_until_parked();
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            None
        });
        task.await.expect("cancel");
        assert!(!cx.has_pending_prompt());
        assert!(!cx.has_global::<CatalogsChanged>());
    }

    #[gpui::test]
    async fn removal_identifies_the_pack_and_allows_cancellation(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let task = cx.update(|window, cx| {
            window.spawn(cx, async |cx| change_catalog(Some(pack("2.0")), cx).await)
        });
        cx.run_until_parked();
        let (title, detail) = cx.pending_prompt().expect("confirm removal");
        assert!(title.contains("lab") && title.contains("2.0"));
        assert!(detail.contains("processor-a") && detail.contains("all your workspaces"));
        cx.simulate_prompt_answer("Cancel");
        task.await.expect("cancel");
        assert!(!cx.has_global::<CatalogsChanged>());
    }

    /// Run the test binary beside the bundled Toolkit in an isolated user profile.
    #[gpui::test]
    async fn real_pack_install_and_remove_through_firmware_prompts(cx: &mut TestAppContext) {
        use crate::{capability_graph, firmware};
        use bkpt_firmware_client::{
            command::{self, QUERY_TIMEOUT},
            graph::{CapabilityGraph, NodeKind},
        };
        use std::{path::PathBuf, sync::atomic::AtomicBool};

        let Some(folder) = std::env::var_os("BKPT_CATALOG_PACK_TEST").map(PathBuf::from) else {
            return;
        };
        let data = PathBuf::from(
            std::env::var_os("BKPT_CATALOG_TEST_DATA")
                .expect("Supply a separate, empty application data root"),
        );
        assert!(data.is_absolute());
        assert_eq!(paths::data_dir().parent(), Some(data.as_path()));
        assert!(
            firmware::installed_catalogs()
                .expect("test profile")
                .is_empty()
        );

        let cx = cx.add_empty_window();
        let install =
            cx.update(|window, cx| window.spawn(cx, async |cx| change_catalog(None, cx).await));
        cx.run_until_parked();
        cx.simulate_path_prompt_response(move |_| {
            Some(vec![folder.join("c5-capabilities-6.bkptcatalog")])
        });
        cx.run_until_parked();
        let (title, detail) = cx.pending_prompt().expect("preview before publishing");
        assert!(title.contains("c5-capabilities") && title.contains("version 6"));
        assert!(detail.contains("NUCLEO-C542RC"));
        assert!(
            firmware::installed_catalogs()
                .expect("before approval")
                .is_empty()
        );
        cx.simulate_prompt_answer("Install");
        install.await.expect("install through the bundled engine");
        cx.read_global::<CatalogsChanged, _>(|updated, _| assert_eq!(updated.0, "c5-capabilities"));

        let cancel = AtomicBool::new(false);
        let (targets, warning) =
            capability_graph::catalog_targets(&cancel).expect("discover installed catalog");
        assert!(warning.is_none(), "{warning:?}");
        let [(route, target)] = targets.as_slice() else {
            panic!("expected one catalog target, found {targets:?}");
        };
        assert_eq!(route, "c5-capabilities");
        assert_eq!(target.id, "NUCLEO-C542RC");
        let settings = firmware::load_settings(&firmware::settings_path()).expect("settings");
        let firmware = firmware::resolve(&settings, None, &firmware::data_directory(), &cancel)
            .expect("resolve installed catalogs");
        assert_eq!(firmware.source, firmware::Source::Catalogs);
        let mut run = |args: &[String]| {
            Ok(firmware
                .tool
                .run(
                    &command::review(args)?,
                    &firmware.runtime.directory,
                    QUERY_TIMEOUT,
                    &cancel,
                )?
                .value)
        };
        let graph =
            CapabilityGraph::load(&mut run, route, &target.id).expect("load capability graph");
        drop(firmware);
        assert!(!graph.edges.is_empty());
        assert_eq!(
            graph
                .nodes
                .iter()
                .filter(|node| node.kind == NodeKind::Capability)
                .count(),
            25
        );

        let installed = firmware::installed_catalogs()
            .expect("installed catalog")
            .pop();
        let remove = cx.update(|window, cx| {
            window.spawn(cx, async move |cx| change_catalog(installed, cx).await)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Remove");
        remove.await.expect("remove installed catalog");
        assert!(
            firmware::installed_catalogs()
                .expect("after removal")
                .is_empty()
        );
        assert!(capability_graph::catalog_targets(&cancel).is_err());
    }
}
