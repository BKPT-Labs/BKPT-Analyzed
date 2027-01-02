// SPDX-License-Identifier: GPL-3.0-or-later
use super::inside::{self, Atlas, Known};
use super::proposals::LinkedFile;
use super::topology::{SearchHit, SearchTarget, Topology};
use super::*;
use gpui_component::input::InputEvent;
use gpui_component::{
    popover::Popover,
    scroll::{Scrollbar, ScrollbarShow},
};
use std::collections::{HashMap, HashSet};
use std::sync::Weak;
use va_gpui_kit::theme::MONO_FONT;

pub(super) struct Row {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) depth: usize,
    pub(super) has_children: bool,
}

#[derive(Default)]
pub(super) struct State {
    collapsed: HashSet<String>,
    revision: Weak<Topology>,
    rows: Vec<Row>,
    scroll: UniformListScrollHandle,
    reveal_selection: bool,
    find: Option<Find>,
    pub(super) selected_part: Option<(String, String)>,
    path_scroll: ScrollHandle,
    path_tail: Option<(String, Option<String>)>,
    signal_revision: Weak<Topology>,
    signal_roots: Rc<Vec<Endpoint>>,
}

impl State {
    pub(super) fn toggle(&mut self, id: &str) {
        if !self.collapsed.remove(id) {
            self.collapsed.insert(id.to_owned());
        }
        self.revision = Weak::new();
    }

    fn fold_all(&mut self, topology: &Topology, collapse: bool) {
        self.collapsed.clear();
        if collapse {
            self.collapsed.extend(
                topology
                    .branch_ids()
                    .filter(|id| !topology.children(id).is_empty())
                    .map(str::to_owned),
            );
        }
        self.revision = Weak::new();
        self.reveal_selection = !collapse;
    }

    /// Whether Find lights the module or layer `id`, as last worked out.
    pub(super) fn is_found(&self, id: &str) -> bool {
        self.find
            .as_ref()
            .and_then(|find| find.found.as_ref())
            .and_then(|cached| cached.found.as_ref())
            .is_some_and(|found| found.modules.contains(id))
    }

    pub(super) fn reveal(&mut self, route: &[String]) {
        for parent in route.iter().take(route.len().saturating_sub(1)) {
            if self.collapsed.remove(parent) {
                self.revision = Weak::new();
            }
        }
        self.reveal_selection = true;
    }

    pub(super) fn rows(&mut self, assembly: &Arc<Assembly>, topology: &Arc<Topology>) -> &[Row] {
        if self.revision.as_ptr() == Arc::as_ptr(topology) {
            return &self.rows;
        }
        self.revision = Arc::downgrade(topology);
        self.rows.clear();
        let mut pending = vec![(assembly.root.as_str(), 0)];
        while let Some((instance, depth)) = pending.pop() {
            let children = topology.children(instance);
            self.rows.push(Row {
                id: instance.to_owned(),
                label: topology.layer_label(instance).to_owned(),
                depth,
                has_children: !children.is_empty(),
            });
            if !self.collapsed.contains(instance) {
                pending.extend(
                    children
                        .iter()
                        .rev()
                        .map(|child| (child.as_str(), depth + 1)),
                );
            }
        }
        &self.rows
    }
}

pub(super) fn render(
    view: &mut SystemGraphView,
    assembly: &Arc<Assembly>,
    cx: &mut Context<SystemGraphView>,
) -> Div {
    let p = current_palette(cx);
    let topology = view.topology(assembly);
    let reveal_selection = std::mem::take(&mut view.explorer.reveal_selection);
    let rows = view.explorer.rows(assembly, &topology);
    let count = rows.len();
    if reveal_selection
        && let Some(index) = view
            .route
            .last()
            .and_then(|id| rows.iter().position(|r| &r.id == id))
    {
        view.explorer
            .scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
    }
    div()
        .flex()
        .flex_col()
        .min_h_0()
        .w(sp(236.))
        .max_w(relative(0.32))
        .flex_shrink_0()
        .border_r_1()
        .border_color(p.border_faint)
        .child(
            div()
                .h(sp(44.))
                .flex()
                .items_center()
                .px(sp(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("System tree"),
        )
        .child({
            let mut actions = div().flex().flex_wrap().px(sp(6.));
            for (selector, label, collapse) in [
                ("system-tree-expand-all", "Expand all", false),
                ("system-tree-collapse-all", "Collapse all", true),
            ] {
                let topology = topology.clone();
                actions = actions.child(
                    div()
                        .id(selector)
                        .debug_selector(move || selector.into())
                        .px(sp(5.))
                        .py(sp(3.))
                        .text_size(sp(11.))
                        .text_color(p.info)
                        .cursor_pointer()
                        .hover(|style| style.bg(p.surface_hover))
                        .child(label)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.explorer.fold_all(&topology, collapse);
                            cx.notify();
                        })),
                );
            }
            actions
        })
        .child(
            uniform_list(
                "system-hierarchy",
                count,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|index| {
                            let row = this.explorer.rows.get(index)?;
                            let id = row.id.clone();
                            let selected = this.route.last() == Some(&id) && !this.show_chip;
                            let fold = id.clone();
                            let expanded = !this.explorer.collapsed.contains(&id);
                            let selector = format!("system-tree-{id}");
                            let fold_selector = format!("system-fold-{id}");
                            let p = current_palette(cx);
                            Some(
                                div()
                                    .h(sp(34.))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .border_l_2()
                                    .border_color(if selected { p.accent } else { p.surface })
                                    .when(selected, |el| el.bg(p.surface_hover))
                                    .pl(sp(4. + row.depth.min(8) as f32 * 11.))
                                    .pr(sp(4.))
                                    .child(if row.has_children {
                                        div()
                                            .id(("system-fold", index))
                                            .debug_selector(move || fold_selector.clone())
                                            .flex_shrink_0()
                                            .w(sp(22.))
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(|el| el.bg(p.surface_hover))
                                            .child(if expanded { "▾" } else { "▸" })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.explorer.toggle(&fold);
                                                cx.notify();
                                            }))
                                            .into_any_element()
                                    } else {
                                        div().w(sp(22.)).flex_shrink_0().into_any_element()
                                    })
                                    .child(
                                        div()
                                            .id(("system-tree-row", index))
                                            .debug_selector(move || selector.clone())
                                            .min_w_0()
                                            .flex_1()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .hover(|el| el.bg(p.surface_hover))
                                            .tooltip(ui::Tooltip::text(format!(
                                                "{} [{}]",
                                                row.label, row.id
                                            )))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(sp(13.))
                                                    .child(row.label.clone()),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.navigate(&id);
                                                cx.notify();
                                            })),
                                    ),
                            )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&view.explorer.scroll)
            .flex_1()
            .min_h_0(),
        )
}
const PAGE: usize = 6;
/// How many cards of declarations a query lists and marks on the picture at
/// most.
const MARKED: usize = 512;

struct Find {
    input: Entity<InputState>,
    _input_events: Subscription,
    revision: Weak<Topology>,
    query: String,
    offset: usize,
    hits: Vec<SearchHit>,
    limit: usize,
    /// The linked files the hits were found among.
    hits_linked: Option<Rc<[LinkedFile]>>,
    hits_atlas: Weak<Known>,
    declared: Option<Rc<Matched>>,
    open: bool,
    instances: Option<(usize, usize)>,
    // The occurrence mounted in each part's place, by parent and part. Only
    // built when a result is a part, once per query and assembly revision.
    mounted: HashMap<(String, String), String>,
    found: Option<FoundFor>,
}

/// The cards of the declarations a query matches, worked out once for the list
/// and the picture.
struct Matched {
    query: String,
    atlas: Weak<Known>,
    /// The best first, with how well each matches and what it is.
    cards: Vec<(u8, String, String)>,
    /// How many there are, also where that is more than are kept.
    all: usize,
    /// Whether some of them are records of a chip's catalog.
    records: bool,
}

impl Matched {
    fn new(atlas: &Atlas, query: &str) -> Self {
        let query = query.trim().to_lowercase();
        let declared = if query.is_empty() { Vec::new() } else { atlas.declared(&query) };
        let all = declared.iter().map(|(_, declared)| declared.cards().len()).sum();
        let cards = declared.iter().flat_map(|(rank, declared)| {
            declared.cards().map(|card| (*rank, format!("{} \u{b7} {}", declared.title, declared.tag), card))
        });
        let records = declared.iter().filter_map(|(_, declared)| declared.cards().next()).any(|card| inside::chip(&card).is_some());
        Self { cards: cards.take(MARKED).collect(), all, records, atlas: atlas.known(), query }
    }

    fn of(kept: &mut Option<Rc<Self>>, atlas: &Atlas, query: &str) -> Rc<Self> {
        let query = query.trim().to_lowercase();
        match kept.as_ref().filter(|kept| kept.query == query && kept.atlas.ptr_eq(&atlas.known())) {
            Some(kept) => kept.clone(),
            None => kept.insert(Rc::new(Self::new(atlas, &query))).clone(),
        }
    }

    /// What to know where not all are shown.
    fn more(&self) -> Option<String> {
        let shown = self.cards.len();
        let what = if self.records { "declarations and catalog records" } else { "declarations" };
        (self.all > shown).then(|| format!("{} {what} match. The first {shown} are listed here and marked in the graph.", self.all))
    }
}

/// What Find lights in the drawing: the modules that match, with every
/// layer above one so the way down to a match is lit, and the conductors and
/// one-way flows of the matching contacts.
pub(super) struct Found {
    pub(super) modules: HashSet<String>,
    pub(super) nets: HashSet<usize>,
    pub(super) flows: HashSet<usize>,
}

/// The marks of one query over one topology and one read of the links file.
struct FoundFor {
    query: String,
    topology: Weak<Topology>,
    linked: Option<Rc<[LinkedFile]>>,
    atlas: Weak<Known>,
    found: Option<Rc<Found>>,
}

/// What `query` lights: `None` when it is empty or matches nothing, so a
/// term without a match dims nothing.
pub(super) fn found_marks(topology: &Topology, query: &str, linked: &[LinkedFile]) -> Option<Found> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }
    let matches = topology.matches(&query);
    let nets: HashSet<usize> = matches
        .contacts
        .iter()
        .filter_map(|contact| topology.net(contact))
        .collect();
    let contacts: HashSet<&Endpoint> = matches.contacts.iter().collect();
    let flows: HashSet<usize> = topology
        .flow_hops()
        .enumerate()
        .filter(|(_, hops)| hops.iter().any(|(from, to)| contacts.contains(from) || contacts.contains(to)))
        .map(|(flow, _)| flow)
        .collect();
    let linked = linked
        .iter()
        .filter(|entry| entry.rank(&query).is_some())
        .flat_map(|entry| entry.occurrences.iter().map(String::as_str));
    let modules = super::proposals::pending_marks(
        matches.occurrences.iter().map(String::as_str).chain(linked),
        |id| topology.parent(id).map(str::to_owned),
    );
    (!modules.is_empty() || !nets.is_empty() || !flows.is_empty()).then_some(Found { modules, nets, flows })
}

fn same_read(first: &Option<Rc<[LinkedFile]>>, second: &Option<Rc<[LinkedFile]>>) -> bool {
    match (first, second) {
        (Some(first), Some(second)) => Rc::ptr_eq(first, second),
        (None, None) => true,
        _ => false,
    }
}

impl SystemGraphView {
    /// Whether anything is typed in Find.
    pub(super) fn is_searching(&self, cx: &App) -> bool {
        self.explorer.find.as_ref().is_some_and(|find| !find.input.read(cx).value().trim().is_empty())
    }
}

/// The marks of what is typed in Find, worked out again only when the
/// query, the topology or the read of the links file changed.
pub(super) fn found(view: &mut SystemGraphView, topology: &Arc<Topology>, cx: &App) -> Option<Rc<Found>> {
    let linked = view.linked_files();
    let atlas = view.atlas().clone();
    let find = view.explorer.find.as_mut()?;
    let value = find.input.read(cx).value();
    let query = value.trim();
    if let Some(cached) = &find.found
        && cached.query == query
        && cached.topology.as_ptr() == Arc::as_ptr(topology)
        && same_read(&cached.linked, &linked)
        && cached.atlas.ptr_eq(&atlas.known())
    {
        return cached.found.clone();
    }
    let files = linked.as_deref().unwrap_or_default();
    let declared = Matched::of(&mut find.declared, &atlas, query);
    let below = found_files(&atlas, files, &declared);
    let found = found_marks(topology, query, files)
        .or_else(|| (!below.is_empty()).then(|| Found { modules: HashSet::new(), nets: HashSet::new(), flows: HashSet::new() }))
        .map(|mut found| {
            found.modules.extend(below);
            Rc::new(found)
        });
    find.found = Some(FoundFor {
        query: query.to_owned(),
        topology: Arc::downgrade(topology),
        linked,
        atlas: atlas.known(),
        found: found.clone(),
    });
    found
}

/// The cards of the linked files a query matches and of the declarations
/// that `declared` has for it, and the ones around them.
fn found_files(atlas: &Atlas, linked: &[LinkedFile], declared: &Matched) -> HashSet<String> {
    let matching = linked.iter().filter(|entry| !declared.query.is_empty() && entry.rank(&declared.query).is_some());
    let files = matching.flat_map(|entry| {
        entry.occurrences.iter().filter_map(move |module| atlas.linked_card(module, &entry.path, entry.symbol.as_deref()))
    });
    files.chain(declared.cards.iter().map(|(_, _, card)| card)).flat_map(|card| inside::chain(card)).map(str::to_owned).collect()
}

/// The declarations a query matches as results, best first.
fn declared_hits(topology: &Topology, atlas: &Atlas, declared: &Matched, limit: usize) -> Vec<SearchHit> {
    let hits = declared.cards.iter().take(limit).map(|(rank, title, card)| {
        let module = inside::owner(card);
        let stops = inside::parse(card).map(|(_, stops)| stops).unwrap_or_default();
        let of = match stops.last() {
            Some(inside::Stop::Node { .. }) => {
                inside::parent(card).and_then(|diagram| atlas.card(diagram)).map(|diagram| format!(" in {}", diagram.title))
            }
            _ => {
                let within = stops.iter().rev().find_map(|stop| match stop {
                    inside::Stop::Symbol { path, .. } => path.rsplit('/').next(),
                    inside::Stop::Chip { target, .. } => Some(target.as_str()),
                    _ => None,
                });
                within.map(|within| format!(" in {within}"))
            }
        };
        SearchHit {
            instance: module.to_owned(),
            additional_instances: Vec::new(),
            label: format!("{title}{} · {}", of.unwrap_or_default(), topology.layer_label(module)),
            target: SearchTarget::Inside(card.clone()),
            rank: *rank,
        }
    });
    hits.collect()
}

/// The linked files `query` matches as results, best first, at most
/// `limit`. Each opens the layer that shows the file on its module.
fn linked_hits(topology: &Topology, linked: &[LinkedFile], query: &str, limit: usize) -> Vec<SearchHit> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, &LinkedFile)> = linked
        .iter()
        .filter_map(|entry| Some((entry.rank(&query)?, entry)))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.truncate(limit);
    ranked
        .into_iter()
        .filter_map(|(rank, entry)| {
            let (first, rest) = entry.occurrences.split_first()?;
            let module = if rest.is_empty() {
                topology.layer_label(first).to_owned()
            } else {
                format!("{} modules", entry.occurrences.len())
            };
            Some(SearchHit {
                instance: first.clone(),
                additional_instances: rest.to_vec(),
                label: format!("{} · linked to {module}", entry.label),
                target: SearchTarget::File(entry.path.clone(), entry.symbol.clone()),
                rank,
            })
        })
        .collect()
}

pub(super) fn location(topology: &Topology, instance: &str) -> String {
    let Some(route) = topology.path(instance) else {
        return instance.to_owned();
    };
    let path = route
        .iter()
        .map(|id| topology.layer_label(id))
        .collect::<Vec<_>>()
        .join(" › ");
    let hidden = if topology.is_hidden(instance) {
        " · hidden"
    } else {
        ""
    };
    format!("{path} [{instance}]{hidden}")
}

pub(super) fn endpoint_label(assembly: &Assembly, endpoint: &Endpoint) -> String {
    let contact = assembly.scene(&endpoint.instance).and_then(|scene| {
        scene
            .contacts
            .iter()
            .find(|contact| contact.id == endpoint.contact)
    });
    contact.map_or_else(
        || endpoint.contact.clone(),
        |contact| {
            let label = if contact.label.is_empty() {
                &contact.id
            } else {
                &contact.label
            };
            if contact.signal.is_empty() || &contact.signal == label {
                label.clone()
            } else {
                format!("{label} · {}", contact.signal)
            }
        },
    )
}

fn open_target(view: &mut SystemGraphView, instance: &str, target: &SearchTarget) {
    let Some(assembly) = view.assembly.clone() else {
        return;
    };
    if *target == SearchTarget::Layer && view.topology(&assembly).group(instance).is_some() {
        view.navigate(instance);
        view.revisit_layer();
        if let Some(find) = &mut view.explorer.find {
            find.open = false;
        }
        return;
    }
    let Some(scene) = assembly.scene(instance) else {
        return;
    };
    if !match target {
        SearchTarget::Layer | SearchTarget::File(..) | SearchTarget::Inside(_) => true,
        SearchTarget::Contact(id) => scene.contacts.iter().any(|contact| &contact.id == id),
        SearchTarget::Part(id) => scene.parts.iter().any(|part| &part.id == id),
    } {
        return;
    }
    view.navigate(instance);
    view.revisit_layer();
    match target {
        SearchTarget::Contact(contact) => view.selected = Some(contact.clone()),
        SearchTarget::Part(part) => {
            let child = view
                .assembly
                .as_ref()
                .and_then(|assembly| {
                    assembly.instances.iter().find(|child| {
                        child.parent.as_deref() == Some(instance)
                            && child.mount.as_ref() == Some(part)
                    })
                })
                .map(|child| child.id.clone());
            if let Some(child) = child {
                view.navigate(&child);
            } else {
                view.explorer.selected_part = Some((instance.to_owned(), part.clone()));
            }
        }
        SearchTarget::File(path, symbol) => view.open_linked_file(instance, path, symbol.as_deref()),
        SearchTarget::Inside(card) => view.open_inside(card),
        SearchTarget::Layer => {}
    }
    if let Some(find) = &mut view.explorer.find {
        find.open = false;
    }
}

fn result_row(
    id: String,
    name: String,
    location: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    route: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let palette = current_palette(cx);
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id.clone())
        .w_full()
        .flex_none()
        .min_w_0()
        .flex()
        .items_center()
        .gap(sp(6.))
        .cursor_pointer()
        .px(sp(8.))
        .py(sp(4.))
        .hover(|el| el.bg(palette.surface_hover))
        .on_click(on_click)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().font_family(MONO_FONT).text_size(sp(12.)).child(name))
                .child(
                    div()
                        .text_color(palette.text_dim)
                        .text_size(sp(10.))
                        .child(location),
                ),
        )
        .children(route)
}

/// What a result adds to a route: the occurrence, one of its contacts, or
/// the occurrence mounted in a part's place. An empty slot adds nothing.
fn route_stop(
    mounted: &HashMap<(String, String), String>,
    instance: &str,
    target: &SearchTarget,
) -> Option<(String, Option<String>)> {
    match target {
        SearchTarget::Layer | SearchTarget::File(..) | SearchTarget::Inside(_) => Some((instance.to_owned(), None)),
        SearchTarget::Contact(contact) => Some((instance.to_owned(), Some(contact.clone()))),
        SearchTarget::Part(part) => mounted
            .get(&(instance.to_owned(), part.clone()))
            .map(|child| (child.clone(), None)),
    }
}

fn route_button(
    view: &SystemGraphView,
    id: String,
    stop: (String, Option<String>),
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let palette = current_palette(cx);
    let on = view.on_route(&stop.0, stop.1.as_deref());
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        .flex_none()
        .size(sp(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(sp(3.))
        .border_1()
        .border_color(if on { palette.accent } else { palette.border })
        .text_color(if on { palette.accent } else { palette.text_dim })
        .text_size(sp(12.))
        .hover(|el| el.border_color(palette.accent).text_color(palette.accent))
        .tooltip(ui::Tooltip::text(if on {
            "On the route. Click to take it off."
        } else {
            "Add to route"
        }))
        .child(if on { "✓" } else { "+" })
        .on_click(cx.listener(move |view, _, _, cx| {
            // The row's own click opens the result.
            cx.stop_propagation();
            view.toggle_route(&stop.0, stop.1.as_deref(), cx);
        }))
        .into_any_element()
}

pub(super) fn find(
    view: &mut SystemGraphView,
    assembly: &Arc<Assembly>,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) -> Div {
    let palette = current_palette(cx);
    if view.explorer.find.is_none() {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Pin, net, part, layer or linked file"));
        let events = cx.subscribe(&input, |view, input, event: &InputEvent, cx| {
            let Some(find) = &mut view.explorer.find else {
                return;
            };
            match event {
                InputEvent::Change => {
                    find.open = true;
                    find.instances = None;
                    find.offset = 0;
                }
                InputEvent::Focus => find.open = true,
                InputEvent::PressEnter { .. } if find.open => {
                    let value = input.read(cx).value();
                    if value.trim().is_empty()
                        || value.trim() != find.query
                        || find.revision.as_ptr() != Arc::as_ptr(view.topology.latest())
                    {
                        return;
                    }
                    if let Some(hit) = find.hits.get(find.offset) {
                        if hit.additional_instances.is_empty() {
                            let (instance, target) = (hit.instance.clone(), hit.target.clone());
                            open_target(view, &instance, &target);
                        } else {
                            find.instances = Some((find.offset, 0));
                        }
                    }
                }
                _ => return,
            }
            cx.notify();
        });
        view.explorer.find = Some(Find {
            input,
            _input_events: events,
            revision: Weak::new(),
            query: String::new(),
            offset: 0,
            limit: 0,
            hits: Vec::new(),
            hits_linked: None,
            hits_atlas: Weak::new(),
            declared: None,
            open: false,
            instances: None,
            mounted: HashMap::new(),
            found: None,
        });
    }
    let topology = view.topology(assembly);
    let linked = view.linked_files();
    let atlas = view.atlas().clone();
    let unsearched = view.unsearched_catalogs();
    let Some(find) = &mut view.explorer.find else {
        return div();
    };
    let input = find.input.clone();
    let mut bar = div()
        .relative()
        .min_w_0()
        .flex()
        .items_center()
        .gap(sp(5.))
        .child(
            div()
                .text_size(sp(12.))
                .text_color(palette.text_dim)
                .child("Find"),
        )
        .child(
            div()
                .id("system-explorer-find")
                .debug_selector(|| "system-explorer-find".into())
                .w(sp(186.))
                .min_w_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, _, cx| {
                        if let Some(find) = &mut view.explorer.find
                            && !find.open
                        {
                            find.open = true;
                            cx.notify();
                        }
                    }),
                )
                .child(Input::new(&input).small().cleanable(true)),
        );
    let value = input.read(cx).value();
    let query = value.trim();
    if query.is_empty() || !find.open {
        return bar;
    }
    let limit = find.offset.saturating_add(PAGE + 1);
    if query != find.query
        || limit != find.limit
        || find.revision.as_ptr() != Arc::as_ptr(&topology)
        || !same_read(&find.hits_linked, &linked)
        || !find.hits_atlas.ptr_eq(&atlas.known())
    {
        let mut hits = topology.search(query, limit);
        hits.extend(linked_hits(&topology, linked.as_deref().unwrap_or_default(), query, limit));
        hits.extend(declared_hits(&topology, &atlas, &Matched::of(&mut find.declared, &atlas, query), limit));
        // A stable sort: within a rank, linked files follow the layers,
        // parts and contacts, and what they declare follows them.
        hits.sort_by_key(|hit| hit.rank);
        hits.truncate(limit);
        find.hits = hits;
        find.hits_linked = linked;
        find.hits_atlas = atlas.known();
        find.query = query.to_owned();
        find.limit = limit;
        find.revision = Arc::downgrade(&topology);
        find.mounted = if find
            .hits
            .iter()
            .any(|hit| matches!(hit.target, SearchTarget::Part(_)))
        {
            assembly
                .instances
                .iter()
                .filter_map(|instance| {
                    Some((
                        (instance.parent.clone()?, instance.mount.clone()?),
                        instance.id.clone(),
                    ))
                })
                .collect()
        } else {
            HashMap::new()
        };
    }
    let Some(find) = &view.explorer.find else {
        return bar;
    };
    let mut results = div()
        .id("system-explorer-results")
        .debug_selector(|| "system-explorer-results".into())
        .w(sp(318.))
        .max_h(sp(320.))
        .overflow_y_scroll()
        .occlude()
        .flex()
        .flex_col()
        .border_1()
        .border_color(palette.border_strong)
        .bg(palette.surface_2)
        .rounded(sp(3.))
        .p(sp(3.));
    if find.hits.is_empty() {
        results = results.child(div().p(sp(6.)).child("No matching pin, net, part, layer or linked file."));
    }
    for (index, hit) in find.hits.iter().enumerate().skip(find.offset).take(PAGE) {
        let count = hit.additional_instances.len() + 1;
        if count == 1 {
            let instance = hit.instance.clone();
            let target = hit.target.clone();
            let route = route_stop(&find.mounted, &instance, &target)
                .map(|stop| route_button(view, format!("system-find-route-{index}"), stop, cx));
            results = results.child(result_row(
                format!("system-find-result-{index}"),
                hit.label.clone(),
                location(&topology, &instance),
                cx.listener(move |view, _, _, cx| {
                    open_target(view, &instance, &target);
                    cx.notify();
                }),
                route,
                cx,
            ));
        } else {
            let show = find.instances.filter(|(slot, _)| *slot == index);
            results = results.child(result_row(
                format!("system-find-result-{index}"),
                hit.label.clone(),
                format!(
                    "{count} instances · {}",
                    if show.is_some() {
                        "Collapse"
                    } else {
                        "Choose instance"
                    }
                ),
                cx.listener(move |view, _, _, cx| {
                    if let Some(find) = &mut view.explorer.find {
                        find.instances = if show.is_some() {
                            None
                        } else {
                            Some((index, 0))
                        };
                        cx.notify();
                    }
                }),
                None,
                cx,
            ));
            if let Some((_, offset)) = show {
                for (number, instance) in std::iter::once(&hit.instance)
                    .chain(&hit.additional_instances)
                    .enumerate()
                    .skip(offset)
                    .take(PAGE)
                {
                    let instance = instance.clone();
                    let target = hit.target.clone();
                    let route = route_stop(&find.mounted, &instance, &target).map(|stop| {
                        route_button(
                            view,
                            format!("system-find-route-{index}-{number}"),
                            stop,
                            cx,
                        )
                    });
                    results = results.child(
                        div()
                            .flex_none()
                            .ml(sp(12.))
                            .border_l_1()
                            .border_color(palette.border_strong)
                            .child(result_row(
                                format!("system-find-occurrence-{index}-{number}"),
                                topology.layer_label(&instance).to_owned(),
                                location(&topology, &instance),
                                cx.listener(move |view, _, _, cx| {
                                    open_target(view, &instance, &target);
                                    cx.notify();
                                }),
                                route,
                                cx,
                            )),
                    );
                }
                if count > PAGE {
                    results = results.child(pager(
                        "system-instance-page",
                        offset,
                        count > offset + PAGE,
                        move |view, offset| {
                            if let Some(find) = &mut view.explorer.find {
                                find.instances = Some((index, offset));
                            }
                        },
                        cx,
                    ));
                }
            }
        }
    }
    let more = find.declared.as_ref().and_then(|declared| declared.more());
    for (selector, more) in [("system-find-more", more), ("system-find-catalogs", unsearched)] {
        let Some(more) = more else { continue };
        results = results.child(
            div()
                .debug_selector(move || selector.into())
                .flex_none()
                .p(sp(6.))
                .text_size(sp(11.))
                .text_color(palette.text_dim)
                .child(more),
        );
    }
    if find.offset > 0 || find.hits.len() > find.offset + PAGE {
        results = results.child(pager(
            "system-find-page",
            find.offset,
            find.hits.len() > find.offset + PAGE,
            |view, offset| {
                if let Some(find) = &mut view.explorer.find {
                    find.offset = offset;
                    find.instances = None;
                }
            },
            cx,
        ));
    }
    let popup = div().absolute().top_full().right_0().child(
        deferred(
            results.on_mouse_down_out(cx.listener(|view, _: &MouseDownEvent, _, cx| {
                if let Some(find) = &mut view.explorer.find {
                    find.open = false;
                    cx.notify();
                }
            })),
        )
        .with_priority(2),
    );
    bar = bar.child(popup);
    bar
}

fn pager(
    id: &'static str,
    offset: usize,
    has_more: bool,
    set: impl Fn(&mut SystemGraphView, usize) + Copy + 'static,
    cx: &mut Context<SystemGraphView>,
) -> Div {
    let mut row = div().flex().items_center().gap(sp(5.));
    if offset > 0 {
        row = row.child(
            Button::new((id, 0usize))
                .xsmall()
                .ghost()
                .label("Previous")
                .on_click(cx.listener(move |view, _, _, cx| {
                    set(view, offset.saturating_sub(PAGE));
                    cx.notify();
                })),
        );
    }
    if has_more {
        row = row.child(
            Button::new((id, 1usize))
                .xsmall()
                .ghost()
                .label("More ›")
                .on_click(cx.listener(move |view, _, _, cx| {
                    set(view, offset + PAGE);
                    cx.notify();
                })),
        );
    }
    row
}

fn layer_pill(
    topology: &Topology,
    instance: &str,
    active: bool,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let palette = current_palette(cx);
    let selector = format!("system-path-{instance}");
    let label = topology.layer_label(instance).to_owned();
    let group = topology.group(instance).is_some();
    let tip = match topology.parent(instance).filter(|_| group) {
        Some(parent) => format!(
            "{label} · your group in {} [{instance}]",
            topology.layer_label(parent)
        ),
        None => format!("{label} [{instance}]"),
    };
    let instance = instance.to_owned();
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex_none()
        .max_w(sp(195.))
        .truncate()
        .rounded(sp(2.))
        .border_1()
        .when(group, |el| el.border_dashed())
        .border_color(palette.border)
        .bg(if active { palette.surface_hover } else { palette.surface })
        .text_color(palette.text)
        .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
        .text_size(sp(11.))
        .px(sp(6.))
        .py(sp(2.))
        .cursor_pointer()
        .hover(|el| el.border_color(palette.accent))
        .tooltip(ui::Tooltip::text(tip))
        .child(label)
        .on_click(cx.listener(move |view, _, _, cx| {
            open_target(view, &instance, &SearchTarget::Layer);
            cx.notify();
        }))
        .into_any_element()
}

enum FooterList {
    Children(String),
    Ancestors(std::ops::Range<usize>),
    Signals(Rc<Vec<Endpoint>>),
    Trace(Endpoint),
}

struct FooterChoice {
    selector: String,
    title: String,
    subtitle: String,
    instance: String,
    target: SearchTarget,
}

impl FooterList {
    fn choice(
        &self,
        index: usize,
        assembly: &Assembly,
        topology: &Topology,
        route: &[String],
    ) -> Option<FooterChoice> {
        let endpoint = match self {
            Self::Trace(selected) => topology.component(selected).get(index).or_else(|| {
                (index == 0 && topology.component(selected).is_empty()).then_some(selected)
            }),
            Self::Signals(roots) => roots.get(index),
            _ => None,
        };
        if let Some(endpoint) = endpoint {
            let instance = &endpoint.instance;
            let label = topology.layer_label(instance);
            let subtitle = match self {
                Self::Signals(_) => format!(
                    "{} layers · {label} [{instance}] / {}",
                    topology.occurrence_count(endpoint),
                    endpoint.contact
                ),
                _ => format!("{label} [{instance}] / {}", endpoint.contact),
            };
            return Some(FooterChoice {
                selector: format!("system-signal-stop-{index}"),
                title: endpoint_label(assembly, endpoint),
                subtitle,
                instance: instance.clone(),
                target: SearchTarget::Contact(endpoint.contact.clone()),
            });
        }
        let (instance, prefix) = match self {
            Self::Children(parent) => (topology.children(parent).get(index)?, "system-path-branch"),
            Self::Ancestors(range) => (route.get(range.clone().nth(index)?)?, "system-path"),
            _ => return None,
        };
        let subtitle = if let Some(group) = topology.group(instance) {
            format!("Your group · {} modules", group.members.len())
        } else {
            let occurrence = assembly
                .instances
                .iter()
                .find(|item| &item.id == instance)?;
            if let Some(mount) = &occurrence.mount {
                format!("{mount} · {instance}")
            } else {
                instance.clone()
            }
        };
        Some(FooterChoice {
            selector: format!("{prefix}-{instance}"),
            title: topology.layer_label(instance).to_owned(),
            subtitle,
            instance: instance.clone(),
            target: SearchTarget::Layer,
        })
    }
}

fn hidden_ancestors(depth: usize) -> std::ops::Range<usize> {
    if depth > 4 { 1..depth - 2 } else { 1..1 }
}


struct FooterPicker {
    id: String,
    label: String,
    heading: String,
    list: FooterList,
    count: usize,
}

impl FooterPicker {
    fn render(
        self,
        assembly: &Arc<Assembly>,
        topology: &Arc<Topology>,
        cx: &Context<SystemGraphView>,
    ) -> Popover {
        let Self {
            id,
            label,
            heading,
            list,
            count,
        } = self;
        let anchor = match &list {
            FooterList::Signals(_) | FooterList::Trace(_) => Anchor::BottomRight,
            _ => Anchor::BottomLeft,
        };
        let selector = id.clone();
        let popover = SharedString::from(format!("{id}-popover"));
        let selector_id = SharedString::from(id);
        let owner = cx.weak_entity();
        let assembly = assembly.clone();
        let topology = topology.clone();
        let list = Rc::new(list);
        Popover::new(popover)
            .anchor(anchor)
            .trigger(
                Button::new(selector_id.clone())
                    .ghost()
                    .xsmall()
                    .debug_selector(move || selector.clone())
                    .label(label)
                    .tooltip(heading.clone()),
            )
            .content(move |_, window, cx| {
                let palette = current_palette(cx);
                let mut panel = div()
                    .id("system-footer-choices")
                    .debug_selector(|| "system-footer-choices".into())
                    .w(sp(440.).min(window.viewport_size().width - sp(40.)))
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(sp(4.))
                    .child(
                        div()
                            .truncate()
                            .text_size(sp(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading.clone()),
                    );
                if let FooterList::Trace(endpoint) = &*list
                    && let Some(caption) = owner
                        .read_with(cx, |view, _| view.test_point_caption(endpoint))
                        .ok()
                        .flatten()
                {
                    panel = panel.child(
                        div()
                            .id("system-footer-probes")
                            .truncate()
                            .text_size(sp(11.))
                            .text_color(palette.text_dim)
                            .tooltip(ui::Tooltip::text(caption.clone()))
                            .child(caption),
                    );
                }
                if count == 0 {
                    return panel.child(
                        div()
                            .text_size(sp(11.))
                            .text_color(palette.text_dim)
                            .child("No cross-layer wiring has been declared."),
                    );
                }
                let scroll = window
                    .use_keyed_state(selector_id.clone(), cx, |_, _| {
                        UniformListScrollHandle::default()
                    })
                    .read(cx)
                    .clone();
                let popup = cx.entity();
                let owner = owner.clone();
                let assembly = assembly.clone();
                let topology = topology.clone();
                let list = list.clone();
                let rows = uniform_list("system-footer-rows", count, move |range, _, cx| {
                    let Some(owner) = owner.upgrade() else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|index| {
                            let row =
                                list.choice(index, &assembly, &topology, &owner.read(cx).route)?;
                            let selector = row.selector;
                            let popup = popup.clone();
                            let owner = owner.clone();
                            let assembly = assembly.clone();
                            let revision = topology.clone();
                            let tooltip = format!("{}\n{}", row.title, row.subtitle);
                            Some(
                                div()
                                    .id(SharedString::from(selector.clone()))
                                    .debug_selector(move || selector.clone())
                                    .h(sp(36.))
                                    .w_full()
                                    .min_w_0()
                                    .px(sp(6.))
                                    .pr(sp(12.))
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|el| el.bg(palette.surface_hover))
                                    .tooltip(ui::Tooltip::text(tooltip))
                                    .child(div().truncate().text_size(sp(12.)).child(row.title))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(sp(10.))
                                            .text_color(palette.text_dim)
                                            .child(row.subtitle),
                                    )
                                    .on_click(move |_, window, cx| {
                                        popup.update(cx, |popover, cx| popover.dismiss(window, cx));
                                        owner.update(cx, |view, cx| {
                                            // A row from before an overlay edit or a
                                            // visibility change may name a node that is gone.
                                            if view.assembly.as_ref().is_some_and(|current| {
                                                Arc::ptr_eq(current, &assembly)
                                            }) && Arc::ptr_eq(view.topology.latest(), &revision)
                                            {
                                                open_target(view, &row.instance, &row.target);
                                                cx.notify();
                                            }
                                        });
                                    }),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&scroll)
                .size_full();
                panel.child(
                    div()
                        .relative()
                        .w_full()
                        .h(sp(count.min(7) as f32 * 36.).min(window.viewport_size().height * 0.5))
                        .child(rows)
                        .child(
                            div().absolute().inset_0().child(
                                Scrollbar::vertical(&scroll)
                                    .id("system-footer-scrollbar")
                                    .scrollbar_show(ScrollbarShow::Scrolling),
                            ),
                        ),
                )
            })
    }
}

pub(super) fn path(
    view: &mut SystemGraphView,
    assembly: &Arc<Assembly>,
    cx: &mut Context<SystemGraphView>,
) -> Div {
    let palette = current_palette(cx);
    let topology = view.topology(assembly);
    let endpoint = view
        .route
        .last()
        .zip(view.selected.as_ref())
        .map(|(instance, contact)| Endpoint {
            instance: instance.clone(),
            contact: contact.clone(),
        });
    let part = view
        .explorer
        .selected_part
        .as_ref()
        .and_then(|(instance, selected)| {
            assembly
                .scene(instance)?
                .parts
                .iter()
                .find(|part| &part.id == selected)
        });
    let selected = if let Some(endpoint) = &endpoint {
        Some(endpoint_label(assembly, endpoint))
    } else if let Some(part) = part {
        Some(if part.label.is_empty() {
            part.id.clone()
        } else {
            part.label.clone()
        })
    } else {
        view.show_chip.then(|| "Chip capabilities".into())
    };
    let mut chain = div()
        .id("system-route-scroll")
        .min_w_0()
        .flex_1()
        .h_full()
        .flex()
        .items_center()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(&view.explorer.path_scroll);
    let hidden = hidden_ancestors(view.route.len());
    let mut segment_count = 0usize;
    for (level, id) in view.route.iter().enumerate() {
        if hidden.contains(&level) {
            if level == hidden.start {
                chain = chain.child(
                    FooterPicker {
                        id: "system-path-ancestors".into(),
                        label: format!("… {}", hidden.len()),
                        heading: format!("{} intermediate layers", hidden.len()),
                        list: FooterList::Ancestors(hidden.clone()),
                        count: hidden.len(),
                    }
                    .render(assembly, &topology, cx),
                );
                segment_count += 1;
            }
            continue;
        }
        let next = view.route.get(level + 1);
        let active = next.is_none() && selected.is_none();
        let children = topology.children(id);
        let mut segment = div()
            .flex_none()
            .flex()
            .items_center()
            .child(layer_pill(&topology, id, active, cx));
        if children.len() > usize::from(next.is_some()) {
            segment = segment.child(
                FooterPicker {
                    id: format!("system-path-children-{id}"),
                    label: format!("▾ {}", children.len()),
                    heading: format!("Layers inside {}", topology.layer_label(id)),
                    list: FooterList::Children(id.clone()),
                    count: children.len(),
                }
                .render(assembly, &topology, cx),
            );
        }
        if !active {
            segment = segment.child(div().w(sp(10.)).h(sp(1.)).bg(palette.border_strong));
        }
        chain = chain.child(segment);
        segment_count += 1;
    }
    if let Some(label) = &selected {
        chain = chain.child(
            div()
                .id("system-path-selection")
                .flex_none()
                .max_w(sp(195.))
                .truncate()
                .font_family(MONO_FONT)
                .text_size(sp(11.))
                .text_color(palette.accent)
                .tooltip(ui::Tooltip::text(label.clone()))
                .child(label.clone()),
        );
        segment_count += 1;
    }
    if let Some(instance) = view.route.last() {
        let tail = (instance.clone(), selected);
        if view.explorer.path_tail.as_ref() != Some(&tail) {
            view.explorer.path_tail = Some(tail);
            view.explorer
                .path_scroll
                .scroll_to_item(segment_count.saturating_sub(1));
        }
    }
    let picker = match endpoint {
        Some(endpoint) => {
            let count = topology.component(&endpoint).len();
            let layers = topology.occurrence_count(&endpoint);
            FooterPicker {
                id: "system-footer-trace".into(),
                label: format!("Trace signal ({})", count.max(1)),
                heading: if count == 0 {
                    "Selected contact · No connections recorded".into()
                } else {
                    format!(
                        "{count} connected endpoints across {layers} {}",
                        if layers == 1 { "layer" } else { "layers" }
                    )
                },
                list: FooterList::Trace(endpoint),
                count: count.max(1),
            }
        }
        None => {
            if view.explorer.signal_revision.as_ptr() != Arc::as_ptr(&topology) {
                view.explorer.signal_revision = Arc::downgrade(&topology);
                view.explorer.signal_roots = Rc::new(topology.cross_signals().cloned().collect());
            }
            let count = view.explorer.signal_roots.len();
            FooterPicker {
                id: "system-footer-signals".into(),
                label: format!("Cross-layer signals ({count})"),
                heading: "Cross-layer signals".into(),
                list: FooterList::Signals(view.explorer.signal_roots.clone()),
                count,
            }
        }
    };
    div()
        .child(
            div()
                .id("system-explorer-path")
                .debug_selector(|| "system-explorer-path".into())
                .w_full()
                .min_w_0()
                .flex_none()
                .h(sp(35.))
                .flex()
                .items_center()
                .gap(sp(7.))
                .px(sp(10.))
                .border_t_1()
                .border_color(palette.border)
                .child(
                    div()
                        .flex_none()
                        .text_size(sp(11.))
                        .text_color(palette.text_dim)
                        .child("Path"),
                )
                .child(chain)
                // Nothing to list, no control: a graph of flows only has no
                // conductor that crosses a layer.
                .when(picker.count > 0, |row| row.child(picker.render(assembly, &topology, cx))),
        )
        .min_w_0()
        .flex_none()
}

#[cfg(test)]
mod footer_tests {
    use super::{Assembly, Endpoint, FooterList, SearchTarget, hidden_ancestors};
    use anyhow::Result;
    use serde_json::json;
    use std::{collections::HashSet, sync::Arc};

    #[test]
    fn branch_and_trace_pickers_reach_late_instances_and_keep_equal_pins_separate() -> Result<()> {
        let endpoint = |instance: &str| json!({"instance":instance,"contact":"bus"});
        let mut instances = vec![json!({"id":"rack","definition":"rack"})];
        let mut connections = Vec::new();
        for slot in 0..64 {
            let id = format!("slot-{slot}");
            instances.push(json!({"id":id,"parent":"rack","definition":"module"}));
            if slot % 2 == 0 {
                connections.push(json!([endpoint("rack"), endpoint(&id)]));
            }
        }
        let scene = |id: &str| {
            json!({
                "id":id,"name":id,"parts":[],"links":[],
                "contacts":[{"id":"bus","label":"Bus","signal":"BUS","at":[0,0,0]}]
            })
        };
        let assembly = Arc::new(Assembly::parse(&serde_json::to_vec(&json!({
            "schema":"bkpt.system-assembly.v1","name":"Rack","basis":"Test fixture","root":"rack",
            "instances":instances,"connections":connections,"scenes":[scene("rack"),scene("module")]
        }))?)?);
        let topology = super::super::topology::Cache::default().get(&assembly);
        let modules = FooterList::Children("rack".into());
        let last = modules
            .choice(63, &assembly, &topology, &[])
            .expect("last module");
        assert_eq!(last.instance, "slot-63");
        assert!(last.title.contains("slot-63"));
        assert_eq!(last.target, SearchTarget::Layer);
        let root = Endpoint {
            instance: "rack".into(),
            contact: "bus".into(),
        };
        let trace = FooterList::Trace(root.clone());
        let stops = (0..topology.component(&root).len())
            .map(|index| {
                let row = trace
                    .choice(index, &assembly, &topology, &[])
                    .expect("connected stop");
                assert_eq!(row.target, SearchTarget::Contact("bus".into()));
                row.instance
            })
            .collect::<HashSet<_>>();
        assert_eq!(stops.len(), 33);
        assert!(stops.contains("slot-62"));
        assert!(!stops.contains("slot-63"));
        Ok(())
    }

    #[test]
    fn compact_path_keeps_root_parent_and_selection_and_exposes_every_omitted_layer() {
        for depth in [0, 1, 2, 4, 5, 16, 512] {
            let hidden = hidden_ancestors(depth);
            let shown = (0..depth)
                .filter(|index| !hidden.contains(index))
                .collect::<Vec<_>>();
            if depth <= 4 {
                assert!(hidden.is_empty());
                assert_eq!(shown.len(), depth);
            } else {
                assert_eq!(shown, [0, depth - 2, depth - 1]);
                assert_eq!(
                    hidden.collect::<Vec<_>>(),
                    (1..depth - 2).collect::<Vec<_>>()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::view_file::{
        self, Op, Target,
        tests::{assembly, grouped},
    };
    use super::{FooterList, Topology, found_marks, location};
    use crate::system_graph::{links_file::{self, LinksFile}, model::Endpoint, proposals::linked_files};
    use anyhow::Result;
    use serde_json::json;
    use std::collections::HashSet;

    fn endpoint(instance: &str, contact: &str) -> Endpoint {
        Endpoint { instance: instance.into(), contact: contact.into() }
    }

    #[test]
    fn a_diagram_is_found_by_its_kind_and_named_with_its_module() -> Result<()> {
        use super::{Matched, SearchTarget, declared_hits, inside};
        use super::super::diagram_list::tests::{MCU, charging, drawn};
        let (assembly, atlas) = drawn(&[charging("Charging", None)?])?;
        let topology = Topology::new(&assembly);
        let card = inside::below(MCU, &inside::Stop::Diagram { id: "charging".to_owned() });
        let labels = |query: &str| {
            let hits = declared_hits(&topology, &atlas, &Matched::new(&atlas, query), 10);
            hits.into_iter().map(|hit| (hit.label, hit.target)).collect::<Vec<_>>()
        };
        let module = topology.layer_label(MCU);
        for query in ["state machine", "State diagram", "charging"] {
            assert_eq!(labels(query).first(), Some(&(format!("Charging · state diagram · {module}"), SearchTarget::Inside(card.clone()))), "{query}");
        }
        assert!(labels("flow").is_empty());
        let state = inside::below(&card, &inside::Stop::Node { id: "idle".to_owned() });
        assert_eq!(labels("idle"), [(format!("Idle · initial state in Charging · {module}"), SearchTarget::Inside(state))]);
        Ok(())
    }

    #[test]
    fn a_file_name_lights_its_card_and_the_layers_around_it_in_the_module() -> Result<()> {
        use crate::system_graph::inside::{Atlas, Found, OfCode, Spelling, Stage, Stop, below, files, layers};
        let a = assembly()?;
        let links: Vec<serde_json::Value> = (0..20)
            .map(|at| {
                json!({"id": format!("l{at}"), "subject": {"occurrence": "root/CH569_MCU"}, "role": "implements",
                       "target": {"path": format!("firmware/part{at:02}.c")}, "evidence": "ev"})
            })
            .collect();
        let file: LinksFile = serde_json::from_value(json!({
            "schema": links_file::SCHEMA, "links": links,
            "evidence": {"ev": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio"}}
        }))?;
        let links = files(&file, &a);
        let known = OfCode { code: None, stage: &Stage::Idle, indexes: &|_| true, name: &str::to_owned, spelling: Spelling::default() };
        let made = layers(&links, &vec![Found::NoDigest; links.len()], &a, known);
        let atlas = Atlas::of(made, None);
        let found = super::found_files(&atlas, &linked_files(&file, &a), &super::Matched::new(&atlas, " Part07 "));
        let all = below("root/CH569_MCU", &Stop::Files);
        let card = below(&all, &Stop::File { path: "firmware/part07.c".to_owned() });
        assert_eq!(found, HashSet::from([all, card]));
        Ok(())
    }

    #[test]
    fn a_match_deep_inside_lights_every_layer_above_it_and_the_wires_of_its_signal() -> Result<()> {
        let a = assembly()?;
        let topology = Topology::viewed(&a, &grouped(&a)?, false);
        let found = found_marks(&topology, " J6 ", &[]).ok_or_else(|| anyhow::anyhow!("J6 lit nothing"))?;
        let mut lit: Vec<&str> = found.modules.iter().map(String::as_str).collect();
        lit.sort();
        assert_eq!(lit.len(), 4, "{lit:?}");
        assert!(lit[..3] == ["root", "root/Service_IO", "root/Service_IO/J6"]);
        assert!(lit[3].starts_with('~'), "the group J6 sits in is lit: {lit:?}");
        assert!(found.nets.is_empty());

        let signal = found_marks(&topology, "pa2", &[]).ok_or_else(|| anyhow::anyhow!("PA2 lit nothing"))?;
        assert_eq!(signal.modules, HashSet::from(["root".to_owned(), "root/CH569_MCU".to_owned()]));
        let carried = topology.net(&endpoint("root/Service_IO/J6", "1"));
        assert!(carried.is_some());
        assert_eq!(signal.nets, carried.into_iter().collect());
        assert!(!signal.nets.contains(&topology.net(&endpoint("root/Service_IO/SW2", "1")).unwrap_or(usize::MAX)));

        let file: LinksFile = serde_json::from_value(json!({
            "schema": links_file::SCHEMA,
            "links": [{"id": "l1", "subject": {"occurrence": "root/Service_IO/SW2"}, "role": "implements",
                       "target": {"path": "firmware/buttons.c", "symbol": "read_buttons"}, "evidence": "ev"}],
            "evidence": {"ev": {"origin": "declaration", "review": "accepted", "source": "engineer", "locator": "Studio"}}
        }))?;
        let linked = linked_files(&file, &a);
        let symbol = found_marks(&topology, "READ_BUTT", &linked).ok_or_else(|| anyhow::anyhow!("the symbol lit nothing"))?;
        assert!(symbol.modules.contains("root/Service_IO/SW2") && symbol.modules.contains("root/Service_IO"));
        assert!(!symbol.modules.contains("root/Service_IO/J6"));

        assert!(found_marks(&topology, "no such thing", &linked).is_none());
        assert!(found_marks(&topology, "   ", &linked).is_none());
        Ok(())
    }

    #[test]
    fn a_group_child_has_a_footer_row_and_locations_follow_the_view() -> Result<()> {
        let a = assembly()?;
        let view = view_file::apply(
            &grouped(&a)?,
            &a,
            &["root".into()],
            Op::Hide(vec![Target::Occurrence("root/Service_IO/FID2".into())]),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let topology = Topology::viewed(&a, &view, false);
        let route = vec!["root".to_owned(), "root/Service_IO".to_owned()];
        let choice = FooterList::Children("root/Service_IO".into())
            .choice(0, &a, &topology, &route)
            .ok_or_else(|| anyhow::anyhow!("no row for the group"))?;
        assert_eq!(choice.title, "User Controls");
        assert!(choice.instance.starts_with('~'));
        assert_eq!(choice.subtitle, "Your group · 2 modules");
        assert_eq!(
            location(&topology, "root/Service_IO/J6"),
            "BKPT1 › Service IO › User Controls › J6 [root/Service_IO/J6]"
        );
        assert!(location(&topology, "root/Service_IO/FID2").ends_with(" · hidden"));
        for show_hidden in [false, true] {
            let topology = Topology::viewed(&a, &view, show_hidden);
            for id in topology.branch_ids() {
                assert!(location(&topology, id).contains(&format!("[{id}]")));
                for index in 0..topology.children(id).len() {
                    assert!(
                        FooterList::Children(id.to_owned())
                            .choice(index, &a, &topology, &route)
                            .is_some(),
                        "{id} child {index}"
                    );
                }
            }
        }
        Ok(())
    }
}
