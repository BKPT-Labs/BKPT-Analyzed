// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Inspection, Provider, Setup, SimulatorInstance, check_impact};
use crate::DebugWorkspace;
use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    VisualTestContext, Window, div, px,
};
use serde_json::json;
use std::sync::Arc;

struct ProbePane(Entity<DebugWorkspace>);

impl Render for ProbePane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = va_gpui_kit::theme::current_palette(cx);
        div().w(px(490.)).child(self.0.update(cx, |ws, cx| {
            ws.simulator_target(
                div().flex().flex_col(),
                ws.live.setup.as_ref().unwrap(),
                true,
                &p,
                cx,
            )
        }))
    }
}

fn descriptor() -> Provider {
    serde_json::from_value(json!({"id":"example","name":"Example","vendor":"Vendor",
        "docs":"https://example.org/simulator","executable_name":"example","platforms":{},
        "capabilities":["gdb","live-read","profile","swo"],"options":[{"id":"realtime","label":"Real time","description":"Honor simulated time","default":false}],"source":"embedded"})).unwrap()
}

fn inspection() -> Inspection {
    serde_json::from_value(json!({"provider":"example","executable":"sim","platform":"native",
        "models":[{"model":"G474","complete":true},{"model":"F103","complete":true},{"model":"H743","complete":true}]})).unwrap()
}

#[test]
fn only_a_launch_failure_marks_provider_features_unavailable() {
    let provider = descriptor();
    for (code, expected) in [
        ("executable_missing", "live watches"),
        ("models_truncated", "discovery is incomplete"),
        ("version_unreadable", "could not confirm"),
    ] {
        let mut inspection = inspection();
        inspection.problems =
            serde_json::from_value(json!([{"code":code,"message":"Simulator response"}])).unwrap();
        let impact = check_impact(&provider, Some(&inspection));
        assert!(impact.contains(expected), "{impact}");
        assert_eq!(
            impact.contains("Unavailable until"),
            code == "executable_missing"
        );
    }
}

#[gpui::test]
fn filter_and_choose_an_mcu_then_follow_a_failed_checks_provider_link(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let ws = cx.new(|_| DebugWorkspace::new());
    let project = tempfile::tempdir().unwrap();
    let mut setup = Setup::draft(project.path().to_owned());
    let simulator = SimulatorInstance {
        id: "bench".into(),
        provider: "example".into(),
        label: "Bench".into(),
        executable: "sim".into(),
        env: Default::default(),
    };
    setup.app_simulators = vec![simulator.clone()];
    setup.select_simulator(&simulator, "cortex-m").unwrap();
    ws.update(cx, |ws, _| {
        ws.live.snapshot.simulator_providers = Some(Arc::new(
            serde_json::from_value(json!({"providers":[descriptor()]})).unwrap(),
        ));
        ws.live
            .snapshot
            .simulator_inspections
            .insert("bench".into(), Ok(Arc::new(inspection())));
        ws.live.setup = Some(setup);
    });
    ws.update(cx, |_, cx| {
        cx.subscribe(&cx.entity(), move |ws, _, event, cx| {
            if let crate::DebugEvent::SaveSetup(setup) = event {
                let saved =
                    bkpt_toolkit_client::configuration::save_setup(*setup.clone())
                        .unwrap();
                ws.saved(Ok(saved), cx);
            }
        })
        .detach();
    });
    let content = cx.new(|_| ProbePane(ws.clone()));
    let window = cx.add_window(move |w, cx| gpui_component::Root::new(content, w, cx));
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    let control = visual.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        w.debug_element_bounds("simulator-mcu").unwrap()
    });
    visual.simulate_click(control.center(), Default::default());
    visual.simulate_input("h74");
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    ws.read_with(cx, |ws, _| {
        assert_eq!(
            ws.live.setup.as_ref().unwrap().simulator_mcu(),
            Some("H743")
        )
    });
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    let toggle = visual.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        w.debug_element_bounds("simulator-option-realtime").unwrap()
    });
    visual.simulate_click(toggle.center(), Default::default());
    let disk = bkpt_toolkit_client::configuration::load_project(
        project.path(),
        std::env::current_exe().unwrap(),
    )
    .unwrap();
    assert!(disk.uses_simulator());
    assert_eq!(disk.simulator_mcu(), Some("H743"));
    assert!(disk.simulator_option(&descriptor().options[0]));
    ws.update(cx, |ws, _| {
        let mut failed = inspection();
        failed.models.clear();
        failed.problems = serde_json::from_value(
            json!([{"code":"executable_missing","message":"Executable not found"}]),
        )
        .unwrap();
        ws.live
            .snapshot
            .simulator_inspections
            .insert("bench".into(), Ok(Arc::new(failed)));
    });
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    let link = visual.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        w.debug_element_bounds("simulator-docs-target").unwrap()
    });
    visual.simulate_click(link.center(), Default::default());
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.org/simulator")
    );
}

#[gpui::test]
fn registering_editing_selecting_and_removing_uses_the_saved_settings(cx: &mut TestAppContext) {
    use super::{SimulatorsEvent, SimulatorsView};
    use bkpt_debug_runtime::app_settings::AppSettings;
    use gpui::{App, WindowHandle};
    let dir = tempfile::tempdir().unwrap();
    let prefs = dir.path().join("bkpt-debugger.json");
    cx.update(gpui_component::init);
    let ws = cx.new(|_| DebugWorkspace::new());
    let view = cx.new(|_| SimulatorsView::new(prefs.clone(), vec![]));
    let checked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    ws.update(cx, |ws, cx| {
        ws.live.setup = Some(Setup::draft(dir.path().to_owned()));
        let checked = checked.clone();
        cx.subscribe(&view, move |ws, _, event, cx| {
            if let SimulatorsEvent::Inspect(instance) = event {
                checked.borrow_mut().push(instance.clone());
            }
            if let SimulatorsEvent::Saved(settings, _) = event {
                ws.live.setup.as_mut().unwrap().app_simulators = settings.simulators.clone();
            }
            ws.simulators_event(event, cx);
        })
        .detach();
        cx.subscribe(&cx.entity(), move |ws, _, event, cx| {
            if let crate::DebugEvent::SaveSetup(setup) = event {
                let saved =
                    bkpt_toolkit_client::configuration::save_setup(*setup.clone())
                        .unwrap();
                ws.saved(Ok(saved), cx);
            }
        })
        .detach();
    });
    let window = cx.add_window({
        let view = view.clone();
        move |w, cx| gpui_component::Root::new(view, w, cx)
    });
    fn click(window: WindowHandle<gpui_component::Root>, cx: &mut TestAppContext, id: &str) {
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let button = visual.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
            w.debug_element_bounds(id)
                .unwrap_or_else(|| panic!("Missing {id}"))
        });
        visual.simulate_click(button.center(), Default::default());
        visual.run_until_parked();
    }
    cx.update_window(window.into(), |_, w, cx: &mut App| {
        view.update(cx, |view, cx| {
            view.providers = Some(Arc::new(
                serde_json::from_value(json!({"providers":[descriptor()]})).unwrap(),
            ));
            view.set_provider("example".into(), w, cx);
            let (_, exe) = view.inputs(w, cx);
            exe.update(cx, |i, cx| {
                i.set_value(
                    std::env::current_exe()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    w,
                    cx,
                )
            });
        })
    })
    .unwrap();
    click(window, cx, "simulator-add");
    let added = AppSettings::load(&prefs).unwrap().simulators;
    assert_eq!(added.len(), 1);
    let id = &added[0].id;
    click(window, cx, &format!("simulator-check-{id}"));
    let inspected = checked.borrow();
    assert_eq!(inspected.last().unwrap().id, *id);
    assert_eq!(inspected.last().unwrap().executable, added[0].executable);
    drop(inspected);
    click(window, cx, &format!("simulator-edit-{id}"));
    cx.update_window(window.into(), |_, w, cx| {
        view.update(cx, |view, cx| {
            let (name, _) = view.inputs(w, cx);
            name.update(cx, |i, cx| i.set_value("Renamed bench", w, cx));
        })
    })
    .unwrap();
    click(window, cx, "simulator-save");
    let edited = AppSettings::load(&prefs).unwrap().simulators;
    assert_eq!(
        (&edited[0].id, edited[0].label.as_str()),
        (id, "Renamed bench")
    );
    click(window, cx, &format!("simulator-use-{id}"));
    let saved = bkpt_toolkit_client::configuration::load_project(
        dir.path(),
        std::env::current_exe().unwrap(),
    )
    .unwrap();
    assert!(saved.uses_simulator());
    assert_eq!(&saved.local.hardware.simulator, id);
    click(window, cx, &format!("simulator-remove-{id}"));
    assert!(AppSettings::load(&prefs).unwrap().simulators.is_empty());
}
