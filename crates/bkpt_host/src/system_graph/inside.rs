// SPDX-License-Identifier: GPL-3.0-or-later
//! The layer open below a module, and what is known of the layers there.
//! `SystemGraphView::route` ends at the module: whatever acts on a module of
//! the design keeps acting on that one.

use super::{SystemGraphView, model::Assembly, topology::Topology};
pub(super) use bkpt_system_graph::inside::*;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Opened {
    /// The way from the last module of the route down to the open layer.
    /// Empty while the module's own layer is open.
    stops: Vec<Stop>,
    atlas: Arc<Atlas>,
}

impl Opened {
    pub(super) fn is_open(&self) -> bool {
        !self.stops.is_empty()
    }

    /// Goes back up to the module's own layer.
    pub(super) fn leave(&mut self) {
        self.stops.clear();
    }

    /// The module of the route is `module` now, or `None` when there is no
    /// graph. A layer below another module is not one below this one.
    pub(super) fn settle(&mut self, module: Option<&str>, same: bool) {
        match module.filter(|_| same) {
            Some(module) => self.atlas.trim(module, &mut self.stops),
            None => self.leave(),
        }
    }
}

/// Everything a layer is drawn from.
#[derive(Clone)]
pub(super) struct Source {
    pub(super) assembly: Arc<Assembly>,
    pub(super) topology: Arc<Topology>,
    pub(super) atlas: Arc<Atlas>,
}

impl Source {
    /// The layer that holds the card of `layer`.
    pub(super) fn parent<'a>(&'a self, layer: &'a str) -> Option<&'a str> {
        parent(layer).or_else(|| self.topology.parent(layer))
    }

    /// Whether there still is such a layer.
    pub(super) fn holds(&self, layer: &str) -> bool {
        self.topology.path(layer).is_some() || self.atlas.sheet(layer).is_some()
    }

    /// The route and the stops that open `id`, a module, a group or a layer
    /// below one. A layer nothing is known of opens the nearest one above it.
    pub(super) fn way(&self, id: &str) -> Option<(Vec<String>, Vec<Stop>)> {
        let module = owner(id);
        let route = self.topology.path(module)?;
        let mut stops = parse(id).map(|(_, stops)| stops).unwrap_or_default();
        self.atlas.trim(module, &mut stops);
        Some((route, stops))
    }
}

impl SystemGraphView {
    pub(super) fn source(&mut self, assembly: &Arc<Assembly>) -> Source {
        Source { assembly: assembly.clone(), topology: self.topology(assembly), atlas: self.inside.atlas.clone() }
    }

    /// The open layer: a module, a group, or the key of a layer below one.
    pub(super) fn open_layer(&self) -> Option<String> {
        self.route.last().map(|module| key(module, &self.inside.stops))
    }

    /// The open layer and every layer around it, the top one first.
    pub(super) fn open_layers(&self) -> Vec<String> {
        let mut layers = self.route.clone();
        if let Some(module) = self.route.last() {
            layers.extend((1..=self.inside.stops.len()).filter_map(|depth| Some(key(module, self.inside.stops.get(..depth)?))));
        }
        layers
    }

    pub(super) fn open_below(&mut self, stops: Vec<Stop>) {
        self.inside.stops = stops;
        if self.inside.is_open() {
            self.wiring_detail = false;
            self.layer_canvas.show_diagram();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        topology::Topology,
        view_file::{self, Op, tests::assembly},
    };
    use super::*;
    use anyhow::{Context as _, Result};
    use std::collections::HashMap;

    fn source(sheets: HashMap<String, Sheet>) -> Result<Source> {
        let assembly = Arc::new(assembly()?);
        let topology = Arc::new(Topology::new(&assembly));
        Ok(Source { assembly, topology, atlas: Arc::new(Atlas::new(HashMap::new(), sheets)) })
    }

    #[test]
    fn a_key_opens_the_module_it_belongs_to_and_the_layers_known_below_it() -> Result<()> {
        let known = source(HashMap::new())?;
        let root = known.assembly.root.clone();
        let module = known.topology.children(&root).first().context("a module")?.clone();
        let files = below(&module, &Stop::Files);
        let file = Stop::File { path: "src/main.c".to_owned() };
        let known = source(HashMap::from([(files.clone(), Sheet::default())]))?;
        let route = vec![root.clone(), module.clone()];
        assert_eq!(known.way(&module), Some((route.clone(), Vec::new())));
        assert_eq!(known.way(&files), Some((route.clone(), vec![Stop::Files])));
        assert_eq!(known.way(&below(&files, &file)), Some((route.clone(), vec![Stop::Files])), "the file is not known");
        assert_eq!(known.way(&format!("{files}\u{1f}?")), Some((route, Vec::new())), "not a key");
        assert_eq!(known.way(&below("root/gone", &Stop::Files)), None);
        assert_eq!((known.parent(&files), known.parent(&module)), (Some(module.as_str()), Some(root.as_str())));
        assert!(known.holds(&files) && known.holds(&module) && !known.holds(&below(&files, &file)));
        Ok(())
    }

    #[test]
    fn the_view_file_keeps_nothing_about_what_is_inside_a_module() -> Result<()> {
        let known = source(HashMap::new())?;
        let root = known.assembly.root.clone();
        let module = known.topology.children(&root).first().context("a module")?.clone();
        let file = view_file::ViewFile::default();
        for card in [below(&module, &Stop::Files), below(&root, &Stop::File { path: "a.c".to_owned() })] {
            let name = || "Name".to_owned();
            let edits = [
                Op::Alias { occurrence: card.clone(), name: name() },
                Op::Group { members: vec![card.clone(), module.clone()], name: name() },
                Op::Group { members: vec![card.clone(), below(&root, &Stop::Files)], name: name() },
                Op::RenameGroup { group: card.clone(), name: name() },
                Op::Hide(vec![view_file::Target::Occurrence(card.clone())]),
                Op::SetIcon { target: card.clone(), icon: Some("processor".to_owned()) },
                Op::NameRow { parent: card.clone(), members: vec![module.clone()], name: name() },
                Op::NameRow { parent: root.clone(), members: vec![card.clone()], name: name() },
            ];
            for (index, op) in edits.into_iter().enumerate() {
                let route = [root.clone(), module.clone()];
                let refused = view_file::apply_in(&file, &known.assembly, &known.topology, &route, op);
                assert!(refused.is_err(), "edit {index} of {}", shown(&card));
            }
        }
        Ok(())
    }
}
