// SPDX-License-Identifier: GPL-3.0-or-later
//! The list of the diagrams that were drawn for the open design, in the
//! header. Its rows are the cards the layers show.

use super::{
    SystemGraphView,
    inside::{self, Atlas, Known, State as CardState},
    look,
    topology::Topology,
};
use bkpt_system_graph::diagram::{Diagram, Kind};
use gpui::{prelude::*, *};
use gpui_component::{
    Sizable as _,
    button::Button,
    input::{Input, InputEvent, InputState},
    popover::{Popover, PopoverState},
};
use std::{
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Weak},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{Palette, current_palette, sp};

const WIDTH: f32 = 420.;
const ROW_HEIGHT: f32 = 40.;
/// Rows shown without scrolling. With more there is a field to narrow them.
const ROWS_SHOWN: usize = 8;

#[derive(Default)]
pub(super) struct State {
    open: bool,
    filter: Option<(Entity<InputState>, Subscription)>,
    listed: Option<Listed>,
    /// The suggested diagrams that were opened, as they were then.
    seen: HashMap<String, Diagram>,
}

struct Listed {
    atlas: Weak<Known>,
    topology: Weak<Topology>,
    rows: Rc<[Row]>,
    /// The suggested ones, by their cards.
    suggested: HashMap<String, Diagram>,
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    card: String,
    kind: Kind,
    name: SharedString,
    /// Its kind, its module and its files.
    place: SharedString,
    status: SharedString,
    suggested: bool,
    stale: bool,
    /// What the filter reads, in lower case.
    words: String,
}

impl Row {
    fn matches(&self, wanted: &str) -> bool {
        wanted.split_whitespace().all(|word| self.words.contains(word))
    }
}

/// Every diagram of the design, the suggested ones first.
fn rows(atlas: &Atlas, topology: &Topology) -> Rc<[Row]> {
    let row = |key: &String| {
        let card = atlas.card(key)?;
        let kind = card.diagram()?;
        let status = if card.state == CardState::Stale { "Stale" } else { card.mark.as_str() };
        let files = atlas.drawn_from(key).unwrap_or_default();
        let place = [kind.name(), topology.layer_label(inside::owner(key)), &files];
        let place = place.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
        Some(Row {
            card: key.clone(),
            kind,
            words: format!("{} {place} {} {status}", card.title, kind.tag()).to_lowercase(),
            name: card.title.clone().into(),
            place: place.into(),
            status: status.to_owned().into(),
            suggested: card.ghost,
            stale: card.state == CardState::Stale,
        })
    };
    atlas.diagrams().iter().filter_map(row).collect()
}


fn button_label(all: usize, new: usize) -> String {
    match new {
        0 => format!("Diagrams ({all})"),
        new => format!("Diagrams ({all}, {new} new)"),
    }
}

impl State {
    /// How many diagrams there are, and how many of the suggested ones were
    /// not opened as they are now. `open` are the open layer and the ones
    /// around it.
    fn counts(&mut self, open: &[String]) -> (usize, usize) {
        let Some(Listed { rows, suggested, .. }) = &self.listed else { return (0, 0) };
        self.seen.retain(|card, _| suggested.contains_key(card));
        for (card, now) in open.iter().filter_map(|layer| suggested.get_key_value(layer)) {
            if self.seen.get(card) != Some(now) {
                self.seen.insert(card.clone(), now.clone());
            }
        }
        (rows.len(), suggested.iter().filter(|(card, now)| self.seen.get(*card) != Some(*now)).count())
    }

    /// The rows that match what is typed, and the field where there is one.
    fn shown(&self, cx: &App) -> (Rc<[Row]>, Option<Entity<InputState>>) {
        let rows = self.listed.as_ref().map(|listed| listed.rows.clone()).unwrap_or_default();
        let Some((filter, _)) = &self.filter else { return (rows, None) };
        let wanted = filter.read(cx).value().trim().to_lowercase();
        let rows = if wanted.is_empty() { rows } else { rows.iter().filter(|row| row.matches(&wanted)).cloned().collect() };
        (rows, Some(filter.clone()))
    }
}

impl SystemGraphView {
    /// Reads the rows again when the cards or the names of the modules are
    /// other ones.
    fn list_diagrams(&mut self) {
        let Some(assembly) = self.assembly.clone() else {
            self.diagram_list.listed = None;
            return;
        };
        let (topology, atlas) = (self.topology(&assembly), self.atlas().clone());
        let current = |listed: &Listed| listed.atlas.ptr_eq(&atlas.known()) && listed.topology.as_ptr() == Arc::as_ptr(&topology);
        if self.diagram_list.listed.as_ref().is_some_and(current) {
            return;
        }
        let before = self.diagram_list.listed.take();
        let rows = rows(&atlas, &topology);
        let mut suggested = HashMap::new();
        if rows.iter().any(|row| row.suggested) {
            // While its batch is drawn again a diagram is still shown as it was.
            let mut known = before.map(|listed| listed.suggested).unwrap_or_default();
            known.extend(self.edit.suggested_diagrams().into_iter().map(|of| (of.card, of.diagram)));
            suggested = rows.iter().filter(|row| row.suggested).filter_map(|row| known.remove_entry(&row.card)).collect();
        }
        self.diagram_list.listed = Some(Listed { atlas: atlas.known(), topology: Arc::downgrade(&topology), rows, suggested });
    }

    fn open_diagram_list(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.diagram_list.open = open;
        self.diagram_list.filter = None;
        if open && self.diagram_list.listed.as_ref().is_some_and(|listed| listed.rows.len() > ROWS_SHOWN) {
            let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Type to narrow the diagrams"));
            filter.focus_handle(cx).focus(window, cx);
            let filtering = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            });
            self.diagram_list.filter = Some((filter, filtering));
        }
        cx.notify();
    }

    /// "Diagrams (n)" in the header where any were drawn: a drop-down that
    /// lists them and leads to the layer of each.
    pub(super) fn diagrams_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.list_diagrams();
        let open = self.open_layers();
        let (all, new) = self.diagram_list.counts(&open);
        if all == 0 && !self.diagram_list.open {
            return None;
        }
        let radius = self.view_radius;
        let button = Button::new("system-diagrams")
            .small()
            .label(button_label(all, new))
            .debug_selector(|| "system-diagrams".into())
            .tooltip("The diagrams drawn for this design. Choose one to open it");
        let button = if new > 0 { look::amber_outline(button, radius, cx) } else { look::quiet(button, radius, cx) };
        let (owner, opener) = (cx.weak_entity(), cx.weak_entity());
        Some(
            Popover::new("system-diagrams-popover")
                .anchor(Anchor::TopRight)
                .on_open_change(move |open, window, cx| {
                    opener.update(cx, |view, cx| view.open_diagram_list(*open, window, cx)).log_err();
                })
                .trigger(button)
                .content(move |_, window, cx| {
                    let p = current_palette(cx);
                    let (rows, filter) = owner.read_with(cx, |view, cx| view.diagram_list.shown(cx)).unwrap_or_default();
                    let (count, viewport) = (rows.len(), window.viewport_size());
                    let owner = owner.clone();
                    let list = uniform_list(
                        "system-diagrams-list",
                        count,
                        cx.processor(move |_: &mut PopoverState, range: std::ops::Range<usize>, _, cx| {
                            let p = current_palette(cx);
                            range.filter_map(|index| Some(line(index, rows.get(index)?, &owner, radius, p, cx))).collect::<Vec<_>>()
                        }),
                    )
                    .size_full();
                    div()
                        .id("system-diagrams-menu")
                        .debug_selector(|| "system-diagrams-menu".into())
                        .w(sp(WIDTH).min((viewport.width - sp(48.)).max(sp(1.))))
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(sp(5.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Diagrams"))
                        .children(filter.map(|filter| {
                            div().debug_selector(|| "system-diagrams-filter".into()).child(Input::new(&filter).small().cleanable(true))
                        }))
                        .when(count == 0, |menu| menu.child(div().text_size(sp(11.)).text_color(p.text_dim).child("No matching diagram")))
                        .child(
                            div()
                                .flex_none()
                                .h(sp(ROW_HEIGHT * count.min(ROWS_SHOWN) as f32).min(viewport.height * 0.6))
                                .child(list),
                        )
                })
                .into_any_element(),
        )
    }
}

fn line(index: usize, row: &Row, owner: &WeakEntity<SystemGraphView>, radius: f32, p: Palette, cx: &mut Context<PopoverState>) -> AnyElement {
    let selector = format!("system-diagrams-row-{index}");
    let (owner, card) = (owner.clone(), row.card.clone());
    let color = match (row.suggested, row.stale) {
        (true, _) => p.accent,
        (_, true) => p.warn,
        _ => p.text_dim,
    };
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .h(sp(ROW_HEIGHT))
        .w_full()
        .px(sp(6.))
        .flex()
        .items_center()
        .gap(sp(8.))
        .cursor_pointer()
        .hover(|el| el.bg(p.surface_hover))
        .rounded(sp(radius))
        .child(svg().path(look::drawing_icon(row.kind)).size(sp(14.)).flex_none().text_color(look::drawing_ink(p)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().min_w_0().truncate().text_size(sp(12.)).child(row.name.clone()))
                .child(div().min_w_0().truncate().text_size(sp(10.)).text_color(p.text_dim).child(row.place.clone())),
        )
        .child(div().flex_none().text_size(sp(10.)).text_color(color).child(row.status.clone()))
        .tooltip(ui::Tooltip::text(format!("{}\n{}", row.name, row.place)))
        .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
            owner
                .update(cx, |view, cx| {
                    view.open_inside(&card);
                    cx.notify();
                })
                .log_err();
            state.dismiss(window, cx);
        }))
        .into_any_element()
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{
        inside::{Atlas, Drawn, Found, Layers, Standing, Stop, below},
        model::Assembly,
        topology::Topology,
        view_file::tests::assembly,
    };
    use super::{HashMap, Listed, State, Weak, button_label, rows};
    use anyhow::{Context as _, Result};
    use serde_json::json;

    pub(in super::super) const MCU: &str = "root/CH569_MCU";

    /// A kept diagram, or a suggested one where nothing is said of its file.
    pub(in super::super) fn charging(label: &str, found: Option<Found>) -> Result<Drawn> {
        let diagram = json!({
            "id": "charging", "kind": "state", "label": label, "subject": MCU, "by": "agent", "edges": [],
            "nodes": [{"id": "idle", "label": "Idle", "role": "initial", "at": {"path": "src/charge.c", "line": 2}}],
            "sources": [{"path": "src/charge.c", "sha256": "a".repeat(64)}],
        });
        let standing = found.map_or(Standing::Suggested(None), |found| Standing::Kept(vec![found]));
        Ok(Drawn { id: label.to_lowercase(), diagram: serde_json::from_value(diagram)?, standing })
    }

    pub(in super::super) fn drawn(diagrams: &[Drawn]) -> Result<(Assembly, Atlas)> {
        let assembly = assembly()?;
        let mut layers = Layers::default();
        layers.add_diagrams(diagrams, &assembly);
        Ok((assembly, Atlas::of(layers, None)))
    }

    #[test]
    fn the_list_says_of_each_diagram_what_its_card_says() -> Result<()> {
        let mut boot = charging("Boot", Some(Found::Differs))?;
        boot.diagram.kind = bkpt_system_graph::diagram::Kind::Flow;
        let (assembly, atlas) = drawn(&[charging("Charging", Some(Found::Same))?, boot, charging("Sleep", None)?])?;
        let topology = Topology::new(&assembly);
        let rows = rows(&atlas, &topology);
        let module = topology.layer_label(MCU);
        let says: Vec<_> = rows.iter().map(|row| (row.name.as_ref(), row.place.to_string(), row.status.as_ref())).collect();
        assert_eq!(says, [
            ("Sleep", format!("State machine \u{b7} {module} \u{b7} src/charge.c"), "Suggested"),
            ("Boot", format!("Flow diagram \u{b7} {module} \u{b7} src/charge.c"), "Stale"),
            ("Charging", format!("State machine \u{b7} {module} \u{b7} src/charge.c"), "Drawn by the agent"),
        ]);
        let first = rows.first().context("a row")?;
        assert!(atlas.card(&first.card).is_some_and(|card| card.ghost) && atlas.sheet(&first.card).is_some(), "it leads to the layer of the card");

        let matching = |wanted: &str| rows.iter().filter(|row| row.matches(wanted)).map(|row| row.name.as_ref()).collect::<Vec<_>>();
        assert_eq!(matching("state machine"), ["Sleep", "Charging"]);
        assert_eq!(matching("state diagram"), ["Sleep", "Charging"]);
        assert_eq!(matching("flow"), ["Boot"]);
        assert_eq!(matching("charge.c stale"), ["Boot"], "in whatever part of the row");
        assert_eq!(matching(""), ["Sleep", "Boot", "Charging"]);
        assert!(matching("elsewhere").is_empty());
        assert!(super::rows(&Atlas::default(), &topology).is_empty());
        Ok(())
    }

    /// Lists `diagrams`, as after a batch came in, was drawn again or went.
    fn list(state: &mut State, diagrams: &[Drawn]) -> Result<()> {
        let (assembly, atlas) = drawn(diagrams)?;
        let card = |of: &Drawn| below(MCU, &Stop::Diagram { id: of.id.clone() });
        let suggested: HashMap<_, _> = diagrams.iter().map(|of| (card(of), of.diagram.clone())).collect();
        let rows = rows(&atlas, &Topology::new(&assembly));
        state.listed = Some(Listed { atlas: Weak::new(), topology: Weak::new(), rows, suggested });
        Ok(())
    }

    #[test]
    fn a_suggested_diagram_is_new_until_it_was_opened_or_is_gone() -> Result<()> {
        let card = |id: &str| below(MCU, &Stop::Diagram { id: id.to_owned() });
        let (one, two) = (charging("One", None)?, charging("Two", None)?);
        let mut state = State::default();
        list(&mut state, &[one.clone(), two.clone()])?;
        assert_eq!(state.counts(&["root".to_owned(), MCU.to_owned()]), (2, 2), "its module is not its layer");
        let idle = below(&card("one"), &Stop::Node { id: "idle".to_owned() });
        assert_eq!(state.counts(&[MCU.to_owned(), card("one"), idle]), (2, 1), "also from one of its states");
        assert_eq!(state.counts(&[]), (2, 1), "and it stays so when it is left");
        list(&mut state, &[one.clone()])?;
        assert_eq!(state.counts(&[]), (1, 0), "the other was kept or discarded, and this one is as it was");
        let mut again = one.clone();
        again.diagram.why = "It also cools down".to_owned();
        list(&mut state, &[again, two])?;
        assert_eq!(state.counts(&[]), (2, 2), "drawn again it is new again");
        Ok(())
    }

    #[test]
    fn a_diagram_that_comes_after_the_last_one_went_is_new() -> Result<()> {
        let mut state = State::default();
        let one = charging("One", None)?;
        list(&mut state, &[one.clone()])?;
        assert_eq!(state.counts(&[below(MCU, &Stop::Diagram { id: "one".to_owned() })]), (1, 0));
        list(&mut state, &[])?;
        assert_eq!(state.counts(&[]), (0, 0));
        list(&mut state, &[one])?;
        assert_eq!(state.counts(&[]), (1, 1), "nothing is remembered of what is gone");
        Ok(())
    }

    #[test]
    fn the_button_says_how_many_there_are_and_how_many_are_new() {
        assert_eq!((button_label(3, 0), button_label(3, 1)), ("Diagrams (3)".to_owned(), "Diagrams (3, 1 new)".to_owned()));
    }
}
