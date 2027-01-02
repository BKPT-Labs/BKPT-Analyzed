// SPDX-License-Identifier: GPL-3.0-or-later
use super::{ScrubSpan, hover_details, same_recording};
use bkpt_debug_runtime::{HistoryRecording, history_query as q};
use serde_json::json;
use std::collections::BTreeMap;

fn recording() -> HistoryRecording {
    let summary: q::Response = serde_json::from_value(json!({
        "part":"summary","supported":true,"reason":null,
        "source":{"schema_version":1,"core_id":"core0","capture_id":"capture1","source_revision":2,
            "image_set":{"primary_image":"app","images":[{"id":"app","elf":"image.elf"}]},
            "image_identities":{"app":"frozen-build"},"load_ranges":{}},
        "metadata":{},"health":[],"meta":null,
        "summary":{"path":"history.vadb","name":"saved history","invocations":1,"functions":1,"maxDepth":0,"t0":0,"t1":100,"warning":null},
        "rows":[],"value":null,"nodes":null,"window":null,"page":null
    })).unwrap();
    let mut window = summary.clone();
    window.part = q::Part::NodesWindow;
    window.nodes = Some(q::Nodes {
        id: vec![3],
        r#fn: vec![1],
        parent: vec![-1],
        depth: vec![0],
        t0: vec![0],
        t1: vec![100],
        kind: vec![0],
        weight: vec![1],
    });
    let function = q::Function {
        id: 1,
        name: "render_task".into(),
        pc: 0x1000,
        size: 100,
        file: "src/task.c".into(),
        line: 42,
        calls: 1,
        self_time: 100,
        incl: 100,
        kind: 0,
        exc_num: 0,
    };
    HistoryRecording {
        path: "history.vadb".into(),
        summary,
        window: Some(window),
        functions: BTreeMap::from([(1, function)]),
        functions_truncated: false,
        invocation: None,
        stack: None,
        branches: None,
        disassembly: None,
    }
}

#[test]
fn graph_identity_includes_full_frozen_provenance_and_recording_path() {
    let a = recording();
    let mut b = a.clone();
    assert!(same_recording(&a, &b));
    b.summary
        .source
        .load_ranges
        .insert("app".into(), vec![[0x1000, 0x2000]]);
    assert!(
        !same_recording(&a, &b),
        "same capture ID with new image ranges is a different source"
    );
    b = a.clone();
    b.summary
        .source
        .image_identities
        .insert("app".into(), "new-build".into());
    assert!(!same_recording(&a, &b));
    b = a.clone();
    b.summary.source.capture_id = "capture2".into();
    assert!(!same_recording(&a, &b));
    b = a.clone();
    b.path = "other/history.vadb".into();
    assert!(!same_recording(&a, &b));
    b = a.clone();
    b.invocation = b.window.clone();
    assert!(
        same_recording(&a, &b),
        "inspector responses do not replace geometry provenance"
    );
}

#[test]
fn grouped_tooltip_labels_representative_function_and_never_an_exact_invocation() {
    let mut r = recording();
    r.window.as_mut().unwrap().nodes.as_mut().unwrap().weight[0] = 500;
    let (compact, full) = hover_details(&r, Some(0));
    assert!(compact.contains("500 grouped calls"));
    assert!(compact.contains("representative: render_task"));
    assert!(full.contains("can contain different functions"));
    assert!(full.contains("Representative entry: 0x00001000"));
    assert!(!full.contains("Invocation 3"));
    let nodes = r.window.as_mut().unwrap().nodes.as_mut().unwrap();
    nodes.id[0] = -1;
    nodes.weight[0] = 1;
    assert!(
        hover_details(&r, Some(0))
            .1
            .contains("representative function")
    );
}

#[test]
fn exact_tooltip_distinguishes_entry_from_callsite_and_gap_reconstruction() {
    let mut r = recording();
    let mut invocation = r.summary.clone();
    invocation.value = Some(q::Invocation {
        id: 3,
        r#fn: 1,
        parent: -1,
        depth: 0,
        t0: 0,
        t1: 100,
        site_pc: 0x2000,
        site_file: "src/main.c".into(),
        site_line: 11,
        kind: 0,
        gap_reconstructed: true,
    });
    r.invocation = Some(invocation);
    let (compact, full) = hover_details(&r, Some(0));
    assert!(compact.contains("src/task.c:42"));
    assert!(!compact.contains('\n'));
    assert!(full.contains("Invocation 3"));
    assert!(full.contains("Function entry: 0x00001000"));
    assert!(full.contains("Called from src/main.c:11 · 0x00002000"));
    assert!(full.contains("Reconstructed across a trace gap"));
    assert_eq!(hover_details(&r, Some(42)), (String::new(), String::new()));
}

#[gpui::test]
fn continuous_growth_keeps_graph_navigation_instead_of_recreating_the_view(cx: &mut gpui::TestAppContext) {
    check_continuous_graph(cx);
}

fn check_continuous_graph(cx: &mut gpui::TestAppContext) {
    use super::{HistoryGraph, HistoryViewPreferences, Range};
    use gpui::AppContext;
    use std::sync::Arc;
    let owner = cx.new(|_| crate::DebugWorkspace::new());
    let mut original = recording();
    original.summary.meta = Some(serde_json::from_value(json!({
        "format":"fixture", "version":1, "unit":"instructions", "cpuHz":225000000,
        "total":100, "branchesRecorded":true, "hasVa":false, "captureSource":"riscv-ntrace-live"
    })).unwrap());
    let graph = cx.new(|_| HistoryGraph::new(owner.downgrade(), Arc::new(original.clone()), HistoryViewPreferences::default(), false));
    graph.update(cx, |graph, cx| {
        graph.range = Range::new(70, 100);
        graph.back.push((Range::new(0, 100), 0.));
        let mut growing = original.clone();
        growing.summary.summary.as_mut().unwrap().t1 = 200;
        graph.sync(Arc::new(growing.clone()), HistoryViewPreferences::default(), false, cx);
        assert_eq!(graph.range, Range::new(170, 200));
        assert_eq!(graph.back.len(), 1);
        graph.range = Range::new(75, 95);
        growing.summary.summary.as_mut().unwrap().t1 = 300;
        graph.sync(Arc::new(growing.clone()), HistoryViewPreferences::default(), false, cx);
        assert_eq!(graph.range, Range::new(75, 95));
        graph.cursor = Some(80);
        graph.scrub = Some(ScrubSpan { earliest: 70, position: 80 });
        growing.summary.summary.as_mut().unwrap().t0 = 100;
        graph.sync(Arc::new(growing), HistoryViewPreferences::default(), false, cx);
        assert_eq!(graph.range, Range::new(100, 120));
        assert!(graph.cursor.is_none());
        assert!(graph.scrub.is_none());
    });
}

#[gpui::test]
fn shift_scrub_reveals_forward_and_dims_again_when_rewound(cx: &mut gpui::TestAppContext) {
    use super::{HistoryGraph, HistoryViewPreferences};
    use gpui::{AppContext, Bounds, Modifiers, MouseMoveEvent, point, px, size};
    use std::sync::Arc;

    let owner = cx.new(|_| crate::DebugWorkspace::new());
    let graph = cx.new(|_| HistoryGraph::new(owner.downgrade(), Arc::new(recording()), HistoryViewPreferences::default(), false));
    graph.update(cx, |graph, cx| {
        graph.geometry.borrow_mut().bounds = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(50.)));
        let calls = [(0, 100), (0, 10), (10, 30), (30, 50), (50, 90), (90, 100)];
        for (position, expected) in [
            (20., [false, true, false, true, true, true]),
            (80., [false, true, false, false, false, true]),
            (40., [false, true, false, false, true, true]),
            (5., [false, false, true, true, true, true]),
        ] {
            graph.motion(&MouseMoveEvent {
                position: point(px(position), px(10.)),
                pressed_button: None,
                modifiers: Modifiers { shift: true, ..Default::default() },
            }, cx);
            let scrub = graph.scrub.expect("Shift motion starts a scrub session");
            assert_eq!(calls.map(|(start, end)| scrub.dimmed(start, end)), expected);
            assert_eq!(graph.cursor, Some(position as u64));
        }
        graph.motion(&MouseMoveEvent {
            position: point(px(95.), px(10.)),
            pressed_button: None,
            modifiers: Modifiers::default(),
        }, cx);
        assert_eq!(graph.scrub, Some(ScrubSpan { earliest: 5, position: 5 }), "ordinary hover preserves the visited span");
        assert_eq!(graph.cursor, Some(5));

        graph.clear(cx);
        assert!(graph.scrub.is_none());
        assert!(graph.cursor.is_none());
        assert!(graph.cursor_wanted.is_none(), "clearing also cancels the queued source follow");
    });
}

#[gpui::test]
fn shift_scrub_survives_query_updates_but_resets_for_navigation_or_new_capture(cx: &mut gpui::TestAppContext) {
    use super::{HistoryGraph, HistoryViewPreferences, Range};
    use gpui::AppContext;
    use std::sync::Arc;

    let owner = cx.new(|_| crate::DebugWorkspace::new());
    let original = recording();
    let preferences = HistoryViewPreferences::default();
    let graph = cx.new(|_| HistoryGraph::new(owner.downgrade(), Arc::new(original.clone()), preferences, false));
    graph.update(cx, |graph, cx| {
        let scrub = ScrubSpan { earliest: 20, position: 70 };
        graph.scrub = Some(scrub);
        let mut refreshed = original.clone();
        refreshed.invocation = refreshed.window.clone();
        graph.sync(Arc::new(refreshed), preferences, false, cx);
        assert_eq!(graph.scrub, Some(scrub));

        graph.cursor_wanted = Some(70);
        graph.reveal(Range::new(0, 100), 0, cx);
        assert!(graph.scrub.is_none(), "a table/graph selection clears even without a viewport change");
        assert!(graph.cursor_wanted.is_none(), "a queued scrub must not replace an explicit selection");
        graph.scrub = Some(scrub);
        graph.cancel_follow(cx);
        assert!(graph.scrub.is_none(), "returning to live code clears the scrub mask");

        graph.scrub = Some(scrub);
        let mut other = original.clone();
        other.summary.source.capture_id = "another-capture".into();
        graph.sync(Arc::new(other), preferences, false, cx);
        assert!(graph.scrub.is_none(), "visited positions belong to one capture");
    });
}

#[test]
fn shift_scrub_keeps_exact_large_positions_and_boundary_calls_visible() {
    let position = u64::MAX - 100;
    let mut scrub = ScrubSpan { earliest: position, position };
    scrub.advance(u64::MAX - 10);
    assert!(!scrub.dimmed(position - 10, position));
    assert!(!scrub.dimmed(u64::MAX - 10, u64::MAX));
    assert!(scrub.dimmed(u64::MAX - 9, u64::MAX));
    scrub.advance(position - 1);
    assert_eq!(scrub.earliest, position - 1);
    assert!(scrub.dimmed(position, u64::MAX));
}

/// A call stack that is this deep, each call inside the one before.
fn nested(depth: u32) -> HistoryRecording {
    let mut r = recording();
    r.summary.summary.as_mut().unwrap().max_depth = depth - 1;
    r.window.as_mut().unwrap().nodes = Some(q::Nodes {
        id: (0..depth as i32).collect(),
        r#fn: vec![1; depth as usize],
        parent: (0..depth as i32).map(|i| i - 1).collect(),
        depth: (0..depth).collect(),
        t0: vec![0; depth as usize],
        t1: vec![100; depth as usize],
        kind: vec![0; depth as usize],
        weight: vec![1; depth as usize],
    });
    r
}

#[gpui::test]
fn the_wheel_scrolls_rows_that_do_not_fit_and_zooms_with_control(cx: &mut gpui::TestAppContext) {
    use super::{HistoryGraph, HistoryViewPreferences};
    use gpui::{AppContext, Bounds, Modifiers, ScrollDelta, ScrollEvent, point, px, size};
    use std::sync::Arc;
    let owner = cx.new(|_| crate::DebugWorkspace::new());
    let wheel = |dy: f32, modifiers| ScrollEvent {
        position: point(px(50.), px(50.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers,
        ..Default::default()
    };
    let control = Modifiers { control: true, ..Default::default() };
    for depth in [40, 3] {
        let graph = cx.new(|_| HistoryGraph::new(owner.downgrade(), Arc::new(nested(depth)), HistoryViewPreferences::default(), false));
        graph.update(cx, |graph, cx| {
            let row = graph.row_height();
            graph.geometry.borrow_mut().bounds = Bounds::new(point(px(0.), px(0.)), size(px(100.), row * 10.));
            let all = graph.range;
            if depth == 3 {
                graph.wheel(&wheel(45., Modifiers::default()), cx);
                assert_eq!(graph.top.get(), 0., "everything fits");
                assert!(graph.range.span() < all.span());
                return;
            }
            graph.wheel(&wheel(f32::from(row) * -2.5, Modifiers::default()), cx);
            assert_eq!((graph.top.get(), graph.range), (2.5, all));
            graph.wheel(&wheel(40., control), cx);
            assert!(graph.range.span() < all.span());
            assert_eq!(graph.top.get(), 2.5, "zooming leaves the rows where they are");
            graph.wheel(&wheel(-5000., Modifiers::default()), cx);
            assert_eq!(graph.top.get(), 30., "the last row stands at the lower edge");
            graph.wheel(&wheel(5000., Modifiers::default()), cx);
            assert_eq!(graph.top.get(), 0.);
            graph.reveal(graph.range, 35, cx);
            assert_eq!(graph.top.get(), 30., "a call that somebody looks for is in the view");
            graph.fit(cx);
            assert_eq!((graph.top.get(), graph.range), (0., all));
        });
    }
}

#[gpui::test]
fn the_graph_fills_its_view_and_its_rows_have_space_for_names(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext, ParentElement, Styled, div, px};
    use std::sync::Arc;
    use va_gpui_kit::theme::{current_palette, sp};
    cx.update(gpui_component::init);
    let owner = cx.new(|_| crate::DebugWorkspace::new());
    struct View(gpui::Entity<crate::DebugWorkspace>);
    impl gpui::Render for View {
        fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            let view = self.0.update(cx, |owner, cx| owner.history_view(&current_palette(cx), cx));
            div().w(px(900.)).h(px(400.)).flex().flex_col().child(view)
        }
    }
    let window = cx.add_window({
        let owner = owner.clone();
        move |_, _| View(owner)
    });
    let mut height = 0.;
    for (depth, selected) in [(40, false), (3, false), (40, true)] {
        let mut shown = nested(depth);
        if selected {
            let mut invocation = shown.summary.clone();
            invocation.value = Some(q::Invocation { id: 1, r#fn: 1, parent: -1, depth: 0, t0: 0, t1: 100, site_pc: 0,
                site_file: String::new(), site_line: 0, kind: 0, gap_reconstructed: false });
            shown.invocation = Some(invocation);
        }
        let shown = Arc::new(shown);
        owner.update(cx, |owner, _| owner.live.snapshot.history.selected = Some(shown.clone()));
        // The second time it knows its size, as it does on the screen.
        for _ in 0..2 {
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            }).unwrap();
            cx.run_until_parked();
        }
        let graph = owner.read_with(cx, |owner, _| owner.live.trace_ui.history.graph.clone().unwrap());
        graph.read_with(cx, |graph, _| {
            let geometry = graph.geometry.borrow();
            let drawn = f32::from(geometry.bounds.size.height);
            assert!(geometry.hits.iter().all(|(rect, _)| rect.size.height >= sp(16.)), "a name needs this much");
            assert_eq!(graph.scrolls.get(), depth == 40);
            if depth == 3 { assert_eq!(geometry.hits.len(), 3); }
            if selected {
                assert!(drawn >= height * 0.5, "the details of a call leave most of the view to the graph: {drawn} of {height}");
            } else {
                assert!(drawn >= 320., "{drawn} of 400 pixels show calls");
                height = drawn;
            }
        });
    }
}
