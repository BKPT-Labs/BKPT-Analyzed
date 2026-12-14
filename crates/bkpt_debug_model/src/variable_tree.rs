// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded presentation state. Expressions come from the debugger, never field-name concatenation.
use crate::{Variable, VariableChildren};
use std::collections::BTreeMap;

pub const VARIABLE_TREE_LIMIT: usize = 512;
pub const VARIABLE_TREE_DEPTH: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(transparent)]
pub struct VariableNodeId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ChildRequest {
    pub node: VariableNodeId,
    pub serial: u64,
    pub expression: String,
    pub from: u32,
}

#[derive(Debug, serde::Serialize)]
pub struct VariableNode {
    pub value: Variable,
    pub depth: u8,
    pub children: Vec<VariableNodeId>,
    pub expanded: bool,
    pub loaded: bool,
    pub next_from: Option<u32>,
    pub pending: Option<ChildRequest>,
    pub error: Option<String>,
}

#[derive(Default, Debug, serde::Serialize)]
pub struct VariableTree {
    roots: Vec<VariableNodeId>,
    nodes: BTreeMap<VariableNodeId, VariableNode>,
    next_id: u64,
    next_request: u64,
}

impl VariableTree {
    pub fn roots(&self) -> &[VariableNodeId] {
        &self.roots
    }
    pub fn node(&self, id: VariableNodeId) -> Option<&VariableNode> {
        self.nodes.get(&id)
    }

    /// Complete a placeholder root without replacing its identity or siblings.
    /// A reset invalidates old IDs; only unresolved roots accept a result.
    pub fn resolve_root(&mut self, id: VariableNodeId, result: Result<Variable, String>) -> bool {
        let Some(node) = self.nodes.get_mut(&id) else {
            return false;
        };
        if node.depth != 0 || node.value.child_expression.is_some() || node.loaded {
            return false;
        }
        match result {
            Ok(mut value) => {
                value.name = node.value.name.clone();
                node.value = value;
            }
            Err(reason) => {
                node.value.presentation = (reason == "native_tool_failed: -var-create: unable to create variable object").then(|| Box::new(
                    crate::VariablePresentation { display_type: None, type_provenance: None, role: "unknown".into(), availability: "unavailable".into(),
                        provenance: "gdb_mi".into(), display_value: Some("Unavailable in this frame".into()), preview: None }
                ));
                node.error = Some(reason.clone());
                node.value.value = reason;
            }
        }
        // Root resolution and child-page loading are separate. A resolved scalar
        // has no children; an expandable root still needs its first child page.
        node.loaded = node.value.child_expression.is_none();
        true
    }

    pub fn reset(&mut self, values: Vec<Variable>) -> Result<(), String> {
        if values.len() > VARIABLE_TREE_LIMIT {
            return Err("Too many variables in this frame".into());
        }
        self.nodes.clear();
        self.roots.clear();
        for value in values {
            let id = self.insert(value, 0);
            self.roots.push(id);
        }
        Ok(())
    }

    pub fn append_root(&mut self, value: Variable) -> Result<VariableNodeId, String> {
        if self.nodes.len() >= VARIABLE_TREE_LIMIT {
            return Err("Variable limit reached; remove an expression or refresh this frame".into());
        }
        let id = self.insert(value, 0);
        self.roots.push(id);
        Ok(id)
    }

    pub fn remove_root(&mut self, id: VariableNodeId) {
        if !self.roots.contains(&id) { return; }
        self.roots.retain(|root| *root != id);
        let mut removed = vec![id];
        while let Some(id) = removed.pop() {
            if let Some(node) = self.nodes.remove(&id) { removed.extend(node.children); }
        }
    }

    fn insert(&mut self, value: Variable, depth: u8) -> VariableNodeId {
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("Variable identity exhausted");
        let id = VariableNodeId(self.next_id);
        self.nodes.insert(
            id,
            VariableNode {
                value,
                depth,
                children: vec![],
                expanded: false,
                loaded: false,
                next_from: None,
                pending: None,
                error: None,
            },
        );
        id
    }

    pub fn toggle(&mut self, id: VariableNodeId) -> Result<Option<ChildRequest>, String> {
        let size = self.nodes.len();
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or("Variable is no longer available")?;
        node.expanded = !node.expanded;
        if !node.expanded || node.loaded || node.pending.is_some() {
            return Ok(None);
        }
        let preview = node.value.presentation.as_mut().and_then(|hint| hint.preview.as_mut());
        if let Some(preview) = preview {
            let depth = node.depth + 1;
            let count = preview.fields.len();
            if depth > VARIABLE_TREE_DEPTH || size + count > VARIABLE_TREE_LIMIT {
                node.error = Some("Variable preview exceeds the tree limits".into());
                return Ok(None);
            }
            let fields = std::mem::take(&mut preview.fields);
            let children = fields.into_iter().map(|field| self.insert(field, depth)).collect();
            let node = self.nodes.get_mut(&id).expect("Existing preview node");
            node.children = children;
            node.loaded = true;
            return Ok(None);
        }
        self.request(id).map(Some)
    }

    /// First page, next page, or retry of the last failed page. One request per node.
    pub fn request(&mut self, id: VariableNodeId) -> Result<ChildRequest, String> {
        let size = self.nodes.len();
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or("Variable is no longer available")?;
        if node.pending.is_some() {
            return Err("This variable is already loading".into());
        }
        let reason = if node.depth >= VARIABLE_TREE_DEPTH {
            Some("Maximum expansion depth reached")
        } else if size >= VARIABLE_TREE_LIMIT {
            Some("Variable limit reached; refresh to inspect different fields")
        } else if node.value.child_expression.is_none() {
            Some("This value has no expandable fields")
        } else if node.loaded && node.next_from.is_none() {
            Some("All fields are loaded")
        } else {
            None
        };
        if let Some(reason) = reason {
            node.error = Some(reason.into());
            return Err(reason.into());
        }
        self.next_request = self
            .next_request
            .checked_add(1)
            .expect("Variable request identity exhausted");
        let request = ChildRequest {
            node: id,
            serial: self.next_request,
            expression: node
                .value
                .child_expression
                .clone()
                .expect("checked expression"),
            from: node.children.len() as u32,
        };
        node.expanded = true;
        node.error = None;
        node.pending = Some(request.clone());
        Ok(request)
    }

    pub fn complete(
        &mut self,
        request: &ChildRequest,
        result: Result<VariableChildren, String>,
    ) -> bool {
        let Some(node) = self.nodes.get(&request.node) else {
            return false;
        };
        if node.pending.as_ref() != Some(request) {
            return false;
        }
        let depth = node.depth + 1;
        let result = result.and_then(|page| {
            if page.from != request.from || page.from as usize != node.children.len() {
                Err("Variable page does not match the requested fields; refresh this frame".into())
            } else if page.variables.len() > 32 || (page.has_more && page.variables.is_empty()) {
                Err("Debugger returned an invalid variable page".into())
            } else if self.nodes.len() + page.variables.len() > VARIABLE_TREE_LIMIT {
                Err("Variable limit reached; refresh to inspect different fields".into())
            } else {
                Ok(page)
            }
        });
        match result {
            Ok(page) => {
                let children = page
                    .variables
                    .into_iter()
                    .map(|v| self.insert(v, depth))
                    .collect::<Vec<_>>();
                let node = self.nodes.get_mut(&request.node).expect("checked node");
                if let Some(mut observed) = page.presentation.filter(|hint| page.from == 0 || hint.display_value.is_some()) {
                    if let Some(previous) = &node.value.presentation {
                        if observed.role == "unknown" { observed.role.clone_from(&previous.role); }
                        if observed.display_type.is_none() {
                            observed.display_type.clone_from(&previous.display_type);
                            observed.type_provenance.clone_from(&previous.type_provenance);
                        }
                    }
                    node.value.presentation = Some(observed);
                }
                node.children.extend(children);
                node.next_from = page.has_more.then_some(node.children.len() as u32);
                node.loaded = true;
                node.pending = None;
                node.error = None;
                if node.children.is_empty() {
                    node.value.child_expression = None;
                }
            }
            Err(reason) => {
                let node = self.nodes.get_mut(&request.node).expect("checked node");
                node.pending = None;
                node.error = Some(reason);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn value(name: &str) -> Variable {
        Variable { presentation: None, expression: None,
            name: name.into(),
            value: "7".into(),
            type_name: Some("int".into()),
            argument: false,
            child_expression: Some(format!("({name}).field")),
        }
    }
    #[test]
    fn expression_roots_preserve_locals_and_removed_trees_reject_late_pages() {
        let mut tree = VariableTree::default();
        tree.reset(vec![value("local")]).unwrap();
        let local = tree.roots()[0];
        let local_read = tree.toggle(local).unwrap().unwrap();
        assert!(tree.complete(&local_read, Ok(page(0, 1, false))));
        let expression = tree.append_root(value("local")).unwrap();
        assert_ne!(expression, local);
        let pending = tree.toggle(expression).unwrap().unwrap();
        tree.remove_root(expression);
        assert!(!tree.complete(&pending, Ok(page(0, 1, false))));
        assert_eq!(tree.roots(), &[local]);
        assert!(tree.node(local).unwrap().expanded);
        assert_eq!(tree.node(local).unwrap().children.len(), 1);
        assert_ne!(tree.append_root(value("replacement")).unwrap(), expression);
    }
    fn page(from: u32, count: usize, has_more: bool) -> VariableChildren {
        VariableChildren {
            presentation: None,
            from,
            has_more,
            variables: (0..count)
                .map(|i| value(&format!("child{}", from as usize + i)))
                .collect(),
        }
    }
    #[test]
    fn a_page_supplies_missing_summary_and_retains_local_role() {
        let mut tree = VariableTree::default();
        let mut known = value("a");
        let make_hint = |role: &str, availability: &str, summary: Option<&str>| Box::new(crate::VariablePresentation { display_type: None, type_provenance: None,
            role: role.into(), availability: availability.into(), provenance: "test".into(),
            display_value: summary.map(str::to_owned), preview: None,
        });
        known.presentation = Some(make_hint("compiler_internal", "not_reported", None));
        let hint = known.presentation.as_mut().unwrap();
        hint.display_type = Some("&mut Reading".into());
        hint.type_provenance = Some("dwarf_type".into());
        tree.reset(vec![known, value("watch")]).unwrap();
        for (i, id) in tree.roots().to_vec().into_iter().enumerate() {
            let pending = tree.toggle(id).unwrap().unwrap();
            let mut result = page(0, 1, false);
            result.presentation = Some(make_hint("unknown", "available", Some("Some(8)")));
            assert!(tree.complete(&pending, Ok(result)));
            let observed = tree.node(id).unwrap().value.presentation.as_ref().unwrap();
            assert_eq!(observed.role, if i == 0 { "compiler_internal" } else { "unknown" });
            assert_eq!(observed.availability, "available");
            assert_eq!(observed.display_type.as_deref(), (i == 0).then_some("&mut Reading"));
            assert_eq!(observed.type_provenance.as_deref(), (i == 0).then_some("dwarf_type"));
            assert_eq!(observed.display_value.as_deref(), Some("Some(8)"));
        }
    }
    #[test]
    fn captured_variant_fields_expand_without_evaluating_a_projection() {
        let mut row = value("Some");
        row.child_expression = None;
        row.presentation = Some(Box::new(crate::VariablePresentation { display_type: None, type_provenance: None,
            role: "active_variant".into(), availability: "available".into(), provenance: "gdb".into(),
            display_value: None, preview: Some(crate::VariablePreview { fields: vec![value("0")], reported: Some(1) }),
        }));
        let mut tree = VariableTree::default();
        tree.reset(vec![row]).unwrap();
        let id = tree.roots()[0];
        assert!(tree.toggle(id).unwrap().is_none());
        let child = tree.node(id).unwrap().children[0];
        assert_eq!(tree.node(child).unwrap().value.name, "0");
        assert!(tree.toggle(id).unwrap().is_none());
        assert!(tree.toggle(id).unwrap().is_none());
        assert_eq!(tree.node(id).unwrap().children, vec![child]);
    }
    #[test]
    fn watch_creation_failure_preserves_the_debugger_error() {
        let mut tree = VariableTree::default();
        let mut root = value("watch");
        root.child_expression = None;
        let id = tree.append_root(root).unwrap();
        let reason = "native_tool_failed: -var-create: unable to create variable object";
        assert!(tree.resolve_root(id, Err(reason.into())));
        let row = tree.node(id).unwrap();
        assert_eq!(row.value.value, reason);
        assert_eq!(row.error.as_deref(), Some(reason));
        assert_eq!(row.value.presentation.as_ref().unwrap().display_value.as_deref(), Some("Unavailable in this frame"));
    }

    #[test]
    fn resolved_roots_preserve_intent_and_reject_results_after_reset() {
        let mut tree = VariableTree::default();
        let mut placeholder = value("saved_expression");
        placeholder.child_expression = None;
        tree.reset(vec![placeholder.clone(), placeholder.clone()])
            .unwrap();
        let old = tree.roots().to_vec();
        assert!(tree.resolve_root(old[0], Ok(value("engine_name"))));
        assert_eq!(tree.node(old[0]).unwrap().value.name, "saved_expression");
        assert_eq!(tree.roots(), old);
        assert!(!tree.resolve_root(old[0], Err("late duplicate".into())));
        assert!(tree.resolve_root(old[1], Err("No symbol in this frame".into())));
        assert!(!tree.resolve_root(old[1], Ok(value("late"))));
        tree.reset(vec![placeholder]).unwrap();
        assert!(!tree.resolve_root(old[0], Ok(value("stale"))));
    }
    #[test]
    fn pages_and_collapse_preserve_roots_siblings_and_child_identity() {
        let mut tree = VariableTree::default();
        tree.reset(vec![value("array"), value("sibling")]).unwrap();
        let roots = tree.roots().to_vec();
        let first = tree.toggle(roots[0]).unwrap().unwrap();
        assert_eq!(first.expression, "(array).field");
        assert!(tree.complete(&first, Ok(page(0, 32, true))));
        let children = tree.node(roots[0]).unwrap().children.clone();
        let next = tree.request(roots[0]).unwrap();
        assert_eq!(next.from, 32);
        // A late duplicate cannot replace a later request, even on the same node.
        assert!(!tree.complete(&first, Ok(page(0, 32, true))));
        assert!(tree.complete(&next, Ok(page(32, 2, false))));
        assert_eq!(tree.roots(), roots);
        assert_eq!(&tree.node(roots[0]).unwrap().children[..32], children);
        assert!(tree.toggle(roots[0]).unwrap().is_none());
        assert!(tree.toggle(roots[0]).unwrap().is_none());
        assert_eq!(tree.node(roots[0]).unwrap().children.len(), 34);
    }
    #[test]
    fn reset_rejects_late_replies_and_bad_pages_are_local_and_retryable() {
        let mut tree = VariableTree::default();
        tree.reset(vec![value("old")]).unwrap();
        let old = tree.toggle(tree.roots()[0]).unwrap().unwrap();
        tree.reset(vec![value("new")]).unwrap();
        assert!(!tree.complete(&old, Ok(page(0, 1, false))));
        let root = tree.roots()[0];
        let current = tree.toggle(root).unwrap().unwrap();
        tree.complete(&current, Ok(page(32, 1, false)));
        assert!(tree.node(root).unwrap().error.is_some());
        assert!(tree.node(root).unwrap().children.is_empty());
        let retry = tree.request(root).unwrap();
        tree.complete(&retry, Ok(page(0, 1, false)));
        assert!(tree.node(root).unwrap().error.is_none());
        assert_eq!(tree.node(root).unwrap().children.len(), 1);
    }
    #[test]
    fn depth_and_handle_bounds_are_enforced_without_discarding_existing_values() {
        let mut tree = VariableTree::default();
        tree.reset(vec![value("root")]).unwrap();
        let mut node = tree.roots()[0];
        for _ in 0..VARIABLE_TREE_DEPTH {
            let request = tree.toggle(node).unwrap().unwrap();
            tree.complete(&request, Ok(page(0, 1, false)));
            node = tree.node(node).unwrap().children[0];
        }
        assert!(tree.toggle(node).is_err());
        tree.reset(
            (0..VARIABLE_TREE_LIMIT - 1)
                .map(|_| value("root"))
                .collect(),
        )
        .unwrap();
        let root = tree.roots()[0];
        let request = tree.toggle(root).unwrap().unwrap();
        tree.complete(&request, Ok(page(0, 2, false)));
        assert!(tree
            .node(root)
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("limit"));
        assert_eq!(tree.roots().len(), VARIABLE_TREE_LIMIT - 1);
    }
}
