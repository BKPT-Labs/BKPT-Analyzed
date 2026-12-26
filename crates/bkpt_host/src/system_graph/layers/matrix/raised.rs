// SPDX-License-Identifier: GPL-3.0-or-later
//! The card under the pointer, drawn out of the Diagram while the picture it
//! is in stays where it is. It rises a little and says what its module is for
//! while the pointer is on it, and the wheel draws it out from there until
//! its own layer opens.

use super::super::super::{
    inside::{self, Source},
    model::Assembly,
    topology::Topology,
};
use super::super::SystemGraphView;
use super::{
    Motion, Moving, State, area_of, blocks, fitted, motion,
    nest::{self, Course, Nest, Place},
};
use gpui::{prelude::*, *};
use std::{
    cell::OnceCell,
    time::{Duration, Instant},
};
use util::ResultExt as _;
use va_gpui_kit::theme::sp;

/// How long the pointer rests on a card before it rises, so that crossing
/// the picture raises nothing.
const DWELL: Duration = Duration::from_millis(90);
/// How long it rests on a card that a raised one covers before that one rises
/// instead, so that the raised card can be read and crossed.
const LINGER: Duration = Duration::from_millis(260);
/// The room of the controls in the top right corner of a card.
const CONTROLS: (f32, f32) = (52., 28.);
/// The most lines of text a raised card shows about its module.
const LINES: usize = 4;
/// The modules named when nothing says what a module is for.
const NAMED: usize = 5;

/// How far a card is drawn out of its picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Reach {
    /// Not at all: it goes back.
    Seat,
    /// A little, while the pointer is on it.
    Pointer,
    /// Until the layer inside it is drawn at this zoom.
    Layer(f32),
}

/// A card drawn out of its picture, or on its way back.
pub(super) struct Raised {
    pub(super) module: String,
    pub(super) reach: Reach,
    /// Where it was drawn last: the place its picture would lie at if it had
    /// grown with the card.
    pub(super) place: Place,
    /// The same before it was moved into view, which is where a motion that
    /// is cut short goes on from.
    way: Place,
    motion: Option<Motion>,
    /// What it covered last, from the corner of the picture's area.
    bounds: Bounds<Pixels>,
    about: OnceCell<Option<String>>,
}

impl Raised {
    pub(super) fn new(module: String, reach: Reach, place: Place, motion: Option<Motion>) -> Self {
        Self { module, reach, place, way: place, motion, bounds: Bounds::default(), about: OnceCell::new() }
    }
}

/// A raised card as this frame draws it.
pub(super) struct Shown {
    pub(super) slot: usize,
    pub(super) place: Place,
    pub(super) bounds: Bounds<Pixels>,
    pub(super) words: Option<Words>,
    pub(super) disclosure: nest::Disclosure,
}

/// What a raised card says about its module.
#[derive(Clone)]
pub(super) struct Words {
    pub(super) text: SharedString,
    pub(super) size: Pixels,
    pub(super) line: Pixels,
    pub(super) lines: usize,
    pub(super) width: Pixels,
    /// The lines of the name above them.
    pub(super) title: usize,
    /// They are under the layer inside the card, not under its name.
    pub(super) below: bool,
    /// How much of them shows, from 0 to 1.
    pub(super) shown: f32,
}

impl State {
    fn slot(&self, module: &str) -> Option<usize> {
        self.card.as_ref()?.children.iter().position(|child| child.id == module)
    }

    /// How the layer of `module` lies in its card, and its way from there to
    /// where it rests; None while that layer is not laid out.
    pub(super) fn course(&self, module: &str) -> Option<(Nest, Course)> {
        let overview = self.overview.as_ref()?;
        let inner = self.nested.layers().get(module)?.overview.front();
        let card = overview.card_rect(self.slot(module)?)?;
        let nest = Nest::new(card, inner)?;
        let unit = f32::from(sp(1.));
        let area = area_of(self.viewport);
        let rest = Place::centred(area, inner, unit, fitted(self.viewport, inner));
        Some((nest, Course::new(&nest, card, self.drawn?, rest, area, unit)))
    }

    /// The raised card at `pointer`, also one on its way back.
    fn raised_at(&self, pointer: Point<Pixels>) -> Option<&Raised> {
        self.raised.iter().rev().find(|raised| raised.bounds.contains(&pointer))
    }

    /// The module whose card in the picture is at `pointer`.
    fn seated_at(&self, pointer: Point<Pixels>) -> Option<String> {
        let overview = self.overview.as_ref()?;
        let point = self.drawn?.point((f32::from(pointer.x), f32::from(pointer.y)), f32::from(sp(1.)));
        Some(self.card.as_ref()?.children.get(overview.module_at(point)?)?.id.clone())
    }

    /// The module whose card is seen at `pointer`: a raised card covers the
    /// picture.
    pub(super) fn module_under(&self, pointer: Point<Pixels>) -> Option<String> {
        match self.raised_at(pointer) {
            Some(raised) => Some(raised.module.clone()),
            None => self.seated_at(pointer),
        }
    }

    /// The module under a card the pointer raised. In a picture drawn small
    /// that card covers the ones beside it, which could not be reached
    /// otherwise.
    fn covered_at(&self, pointer: Point<Pixels>) -> Option<String> {
        let raised = self.raised_at(pointer).filter(|raised| raised.reach == Reach::Pointer)?;
        let zoom = nest::text_zoom(raised.place.zoom);
        let corner = raised.bounds.origin + point(raised.bounds.size.width - sp(CONTROLS.0 * zoom), sp(CONTROLS.1 * zoom));
        if pointer.x > corner.x && pointer.y < corner.y {
            return None;
        }
        self.seated_at(pointer).filter(|module| *module != raised.module)
    }

    /// Nothing rises until the pointer moves again.
    pub(super) fn forget_pointer(&mut self) {
        (self.pointed, self.rising) = (None, None);
    }

    /// The card the wheel drew out, if one is.
    pub(super) fn drawn_out(&self) -> Option<&Raised> {
        self.raised.iter().rev().find(|raised| matches!(raised.reach, Reach::Layer(_)))
    }

    fn reached(&self, module: &str, reach: Reach) -> Option<Place> {
        let (base, unit) = (self.drawn?, f32::from(sp(1.)));
        match reach {
            Reach::Seat => return Some(base),
            Reach::Layer(zoom) => {
                if let Some((nest, course)) = self.course(module) {
                    return Some(nest.outward(course.at(zoom), unit));
                }
            }
            Reach::Pointer => {}
        }
        let rect = self.overview.as_ref()?.card_rect(self.slot(module)?)?;
        let scale = base.zoom * unit;
        let middle = (base.at.0 + (rect.x + rect.w / 2.) * scale, base.at.1 + (rect.y + rect.h / 2.) * scale);
        Some(base.zoomed(middle, nest::raised(base.zoom)))
    }

    /// Sends the card of `module` as far out as `reach`. Any other card goes
    /// back: one is out at a time.
    pub(super) fn raise(&mut self, module: &str, reach: Reach, kind: Moving, cx: &mut Context<SystemGraphView>) {
        if reach != Reach::Seat {
            let others: Vec<String> = self
                .raised
                .iter()
                .filter(|raised| raised.module != module && raised.reach != Reach::Seat)
                .map(|raised| raised.module.clone())
                .collect();
            for other in others {
                self.raise(&other, Reach::Seat, Moving::Zoom, cx);
            }
        }
        let Some((base, end)) = self.drawn.zip(self.reached(module, reach)) else {
            return;
        };
        let mut raised = match self.raised.iter().position(|raised| raised.module == module) {
            Some(at) if self.raised.get(at).is_some_and(|raised| raised.reach == reach) => return,
            // The last one is drawn on top.
            Some(at) => self.raised.remove(at),
            None if reach == Reach::Seat => return,
            None => Raised::new(module.to_owned(), reach, base, None),
        };
        let length = match kind {
            Moving::Glide => nest::GLIDE,
            Moving::Lift => nest::LIFT,
            Moving::Zoom | Moving::Fade => raised.way.travel(end),
        };
        raised.reach = reach;
        raised.motion = (!cx.reduce_motion()).then(|| motion(kind, raised.way, None, length, cx));
        self.raised.push(raised);
    }

    /// Puts the card the wheel drew out back, and tells whether there was one.
    pub(super) fn put_back(&mut self, cx: &mut Context<SystemGraphView>) -> bool {
        let Some(module) = self.drawn_out().map(|raised| raised.module.clone()) else {
            return false;
        };
        self.raise(&module, Reach::Seat, Moving::Zoom, cx);
        true
    }

    /// What is raised, for the automation report.
    #[cfg(feature = "automation")]
    pub(super) fn raised_report(&self) -> serde_json::Value {
        self.raised
            .iter()
            .map(|raised| {
                serde_json::json!({
                    "module": inside::shown(&raised.module),
                    "reach": match raised.reach {
                        Reach::Seat => "seat",
                        Reach::Pointer => "pointer",
                        Reach::Layer(_) => "layer",
                    },
                    "moving": raised.motion.is_some(),
                    "zoom": raised.place.zoom,
                    "left": f32::from(raised.bounds.origin.x),
                    "top": f32::from(raised.bounds.origin.y),
                    "width": f32::from(raised.bounds.size.width),
                    "height": f32::from(raised.bounds.size.height),
                })
            })
            .collect()
    }
}

/// The pointer moved over the picture, `pointer` from the corner of its area,
/// or left it. The card it rests on rises, and one it left goes back.
pub(super) fn point_at(view: &mut SystemGraphView, pointer: Option<Point<Pixels>>, cx: &mut Context<SystemGraphView>) {
    let (chatting, open) = (view.has_node_chat(), view.open_layer());
    let state = &mut view.layer_canvas.matrix;
    if chatting || open.as_ref() != Some(&state.instance) {
        return;
    }
    let over = pointer.and_then(|pointer| state.module_under(pointer));
    let left = state.raised.iter().rev().find(|raised| {
        over.as_ref() != Some(&raised.module)
            && match raised.reach {
                Reach::Seat => false,
                Reach::Pointer => true,
                // Beside the picture the pointer reaches for something else,
                // such as the details of what is drawn out.
                Reach::Layer(_) => pointer.is_some(),
            }
    });
    if let Some((module, reach)) = left.map(|raised| (raised.module.clone(), raised.reach)) {
        if reach == Reach::Pointer {
            state.raise(&module, Reach::Seat, Moving::Lift, cx);
        } else {
            state.raise(&module, Reach::Seat, Moving::Zoom, cx);
            // The rest of the turn that was putting it back is not meant for
            // the picture.
            state.spent = Some((false, Instant::now()));
        }
        cx.notify();
    }
    let covered = pointer.and_then(|pointer| state.covered_at(pointer));
    let wait = if covered.is_some() { LINGER } else { DWELL };
    let module = covered.or(over);
    if module == state.pointed {
        return;
    }
    state.pointed = module.clone();
    state.rising = module.map(|module| {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |view, cx| {
                let chatting = view.has_node_chat();
                let state = &mut view.layer_canvas.matrix;
                let out = state.raised.iter().any(|raised| raised.module == module && raised.reach != Reach::Seat);
                if !chatting && !out && state.pointed.as_ref() == Some(&module) {
                    state.raise(&module, Reach::Pointer, Moving::Lift, cx);
                    cx.notify();
                }
            })
            .log_err();
        })
    });
}

/// What the design says a module is for, or else what is inside it, after the
/// name it was `recorded` under where the engineer gave it another.
fn about(assembly: &Assembly, topology: &Topology, module: &str, recorded: Option<&str>) -> Option<String> {
    let intent = assembly.scene(module).filter(|_| topology.group(module).is_none()).and_then(|scene| scene.intent.as_ref());
    let inside = topology.children(module);
    let said = match intent.map(|intent| (intent.preview.trim(), intent.more)) {
        Some((text, more)) if !text.is_empty() => Some(format!("{text}{}", if more { "\u{2026}" } else { "" })),
        _ if inside.is_empty() => None,
        _ => {
            let names: Vec<&str> = inside.iter().take(NAMED).map(|id| topology.layer_label(id)).collect();
            let more = inside.len().saturating_sub(names.len());
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            Some(format!("Inside: {}{more}", names.join(", ")))
        }
    };
    let parts: Vec<&str> = recorded.into_iter().chain(said.as_deref()).collect();
    (!parts.is_empty()).then(|| parts.join(". "))
}

/// Puts the raised cards where this frame draws them, the last on top, and
/// gives them with how much of the picture shows behind them.
pub(super) fn settle(
    view: &mut SystemGraphView,
    source: &Source,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) -> (Vec<Shown>, f32) {
    let (still, chatting) = (cx.reduce_motion(), view.has_node_chat());
    let state = &mut view.layer_canvas.matrix;
    // The pointer left the window, which no move of it tells.
    let in_window = window.is_window_hovered();
    if std::mem::replace(&mut state.in_window, in_window) && !in_window && !chatting {
        state.forget_pointer();
        let pointed = state.raised.iter().find(|raised| raised.reach == Reach::Pointer);
        if let Some(module) = pointed.map(|raised| raised.module.clone()) {
            state.raise(&module, Reach::Seat, Moving::Lift, cx);
        }
    }
    let mut all = std::mem::take(&mut state.raised);
    let Some((base, overview)) = state.drawn.zip(state.overview.clone()) else {
        return (Vec::new(), 1.);
    };
    let (area, unit) = (area_of(state.viewport), f32::from(sp(1.)));
    let (mut shown, mut behind) = (Vec::new(), 1_f32);
    all.retain_mut(|raised| {
        let Some((slot, to)) = state.slot(&raised.module).zip(state.reached(&raised.module, raised.reach)) else {
            return false;
        };
        let Some(rect) = overview.card_rect(slot) else {
            return false;
        };
        let mut place = to;
        if let Some(motion) = raised.motion.take_if(|motion| !still && motion.progress(now) < 1.) {
            place = motion.from.toward(to, motion.progress(now));
            raised.motion = Some(motion);
            window.request_animation_frame();
        } else {
            raised.motion = None;
            if raised.reach == Reach::Seat {
                return false;
            }
        }
        let risen = nest::risen(base.zoom, place.zoom);
        let course = state.course(&raised.module);
        let layer = course.map(|(nest, course)| (course, nest.inward(place, unit).zoom));
        let pictured = state.nested.layers().get(&raised.module).is_some_and(|laid| laid.overview.shows_inside());
        let disclosure = nest::drawn_out(base.zoom, place.zoom, pictured);
        // Where the cards of the picture show their layers, the words go
        // under that.
        let below = nest::disclosure(base.zoom, pictured).inside > 0.;
        let room = if below { 1. } else { disclosure.summary };
        let speaks = risen * room * layer.map_or(1., |(course, zoom)| course.speaks(zoom, pictured));
        if let Some((course, zoom)) = layer {
            behind = behind.min(course.behind(zoom));
        }
        let child = state.card.as_ref().and_then(|card| card.children.get(slot));
        let about = raised.about.get_or_init(|| match child.and_then(|child| child.inside.as_ref()) {
            Some(card) => Some(card.about.clone()).filter(|text| !text.is_empty()),
            None => {
                let recorded = child.and_then(|child| child.recorded.as_deref());
                about(&source.assembly, &source.topology, &raised.module, recorded)
            }
        });
        let words = about.as_ref().filter(|_| speaks > 0.).map(|text| {
            let title = overview.title_lines(slot, place.zoom, window);
            let named = child.filter(|_| below && title > 1);
            // Its name has one line above a layer.
            let text = named.map_or_else(|| text.clone(), |child| format!("{}. {text}", child.title));
            let zoom = place.zoom.max(nest::raised(base.zoom));
            Words { title: if below { 1 } else { title }, below, shown: speaks, ..words(&text, rect.w, zoom, window) }
        });
        let scale = place.zoom * unit;
        let mut height = rect.h * scale;
        if let Some(words) = &words {
            let needed = overview.height_with(slot, place.zoom, words, window);
            height += (f32::from(needed) - height).max(0.) * words.shown;
        }
        raised.way = place;
        place = nest::held(rect, base, place, height, area, unit);
        raised.place = place;
        raised.bounds = Bounds::new(
            point(px(place.at.0 + rect.x * scale), px(place.at.1 + rect.y * scale)),
            size(px(rect.w * scale), px(height)),
        );
        shown.push(Shown { slot, place, bounds: raised.bounds, words, disclosure });
        true
    });
    state.raised = all;
    (shown, behind)
}

/// Lays `text` out for a card `width` picture units wide, drawn at `zoom`. It
/// keeps its size and its lines while the card rises to that.
fn words(text: &str, width: f32, zoom: f32, window: &Window) -> Words {
    let size = sp(nest::text_size(10.5, zoom));
    let width = sp(width * zoom) - sp(blocks::CARD_PAD.0 * 2. * nest::text_zoom(zoom)) - px(2.);
    let text = SharedString::from(text.replace(['\n', '\r'], " "));
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    // Measured a little narrower: the card's own font may run wider.
    let lines = window
        .text_system()
        .shape_text(text.clone(), size, &[run], Some(width * 0.95), Some(LINES))
        .log_err()
        .map_or(1, |lines| lines.iter().map(|line| line.wrap_boundaries().len() + 1).sum::<usize>());
    Words { text, size, line: (size * 1.4).ceil(), lines: lines.clamp(1, LINES), width, title: 1, below: false, shown: 1. }
}

#[cfg(test)]
mod tests {
    use super::super::super::super::{topology::Topology, view_file::tests::assembly};
    use super::about;
    use anyhow::{Context as _, Result};

    #[test]
    fn a_raised_card_says_what_its_module_is_for_or_else_what_is_inside() -> Result<()> {
        let mut assembly = assembly()?;
        let topology = Topology::new(&assembly);
        let root = assembly.root.clone();
        let module = topology.children(&root).iter().find(|id| !topology.children(id).is_empty());
        let module = module.context("the fixture has layers inside layers")?.clone();
        let said = about(&assembly, &topology, &module, None).context("it has modules inside")?;
        let first = topology.layer_label(topology.children(&module).first().context("an inner module")?);
        assert!(said.starts_with("Inside: ") && said.contains(first), "{said}");

        let definition = assembly.instances.iter().find(|instance| instance.id == module).context("placed")?.definition.clone();
        let scene = assembly.scenes.iter_mut().find(|scene| scene.id == definition).context("defined")?;
        scene.intent = Some(serde_json::from_str(r#"{"preview": "Holds the logic", "more": true}"#)?);
        assert_eq!(about(&assembly, &topology, &module, None).as_deref(), Some("Holds the logic\u{2026}"));
        let renamed = about(&assembly, &topology, &module, Some("Recorded name: U1 [root/u1]"));
        assert_eq!(renamed.as_deref(), Some("Recorded name: U1 [root/u1]. Holds the logic\u{2026}"));
        Ok(())
    }
}
