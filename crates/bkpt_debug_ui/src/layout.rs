// SPDX-License-Identifier: GPL-3.0-or-later
//! A starting preset for the shared tiling engine, never a fixed arrangement.
use crate::{PanelInstance, PanelKind};
use va_gpui_kit::layout::{DropEdge, Layout, LayoutNode, SplitAxis};

pub(crate) fn reveal_panel(layout: &mut Layout<PanelInstance>, kind: PanelKind) {
    use PanelKind::*;
    let panel = kind.primary();
    if !layout.is_open(panel) {
        if kind == DebugTimeline {
            let timeline = layout.new_tile(vec![panel]);
            layout.root = Some(match layout.root.take() {
                Some(workspace) => LayoutNode::Split { axis: SplitAxis::Vertical, weights: vec![0.76, 0.24], children: vec![workspace, timeline] },
                None => timeline,
            });
        } else if kind == Targets {
            open_targets(layout);
        } else {
            let anchors: &[PanelKind] = match kind {
                FaultAnalyzer | Watch | Peripherals | Symbols | Registers | CallStack | Breakpoints =>
                    &[Symbols, Watch, Peripherals, Registers, CallStack, Breakpoints],
                Source | Memory | Traces | EtmHistory | CodeImpact | CapabilityGraph => &[Source, Traces, Memory, EtmHistory, CodeImpact],
                Instruments => &[Traces, Source, Memory, EtmHistory, CodeImpact],
                ViewAlyzerTraces => &[Traces, Source, Memory],
                ViewAlyzerTimeline => &[HardwareTrace, ItmConsole, Events],
                ViewAlyzerLog | ItmConsole | PcSampling | HardwareTrace | Events =>
                    &[HardwareTrace, Events, ItmConsole, PcSampling],
                Evidence => &[Events, HardwareTrace],
                EtmFunctions => &[Symbols, Watch, Registers],
                EtmCallGraph => &[Events, HardwareTrace, ItmConsole],
                Targets | DebugTimeline => &[],
            };
            let tile = anchors.iter().find_map(|anchor| {
                layout.tile_ids().into_iter().find(|id| {
                    layout.tile_items(*id).is_some_and(|items| items.contains(&anchor.primary()))
                })
            }).or_else(|| layout.tile_ids().into_iter().find(|id| {
                layout.tile_items(*id).is_some_and(|items| !items.contains(&Targets.primary()))
            }));
            if let Some(tile) = tile {
                layout.add_to_tile(panel, tile);
            } else if let Some(targets) = layout.root.take() {
                let content = layout.new_tile(vec![panel]);
                layout.root = Some(LayoutNode::Split {
                    axis: SplitAxis::Horizontal,
                    weights: vec![0.32, 0.68],
                    children: vec![targets, content],
                });
            }
        }
    }
    layout.open(panel, true);
}

/// Where a view brought forward for the agent opens: a tab on the Code tile,
/// which is usually the largest, instead of a new split. Traces gets its own
/// tile below Code so the source and the plot stay visible together. Setup
/// keeps its own column, where the engineer's Setup opens it. A view already
/// open stays where the engineer put it and is only shown.
pub(crate) fn reveal_agent_panel(layout: &mut Layout<PanelInstance>, kind: PanelKind) {
    let panel = kind.primary();
    if kind == PanelKind::Targets {
        return reveal_panel(layout, kind);
    }
    if !layout.is_open(panel) {
        let code = layout.find_tile_of(PanelKind::Source.primary());
        match code.or_else(|| largest_tile(layout)) {
            Some(tile) if kind == PanelKind::Traces && code.is_some() => layout.split_with(panel, tile, DropEdge::Bottom),
            Some(tile) => layout.add_to_tile(panel, tile),
            None => reveal_panel(layout, kind),
        }
    }
    layout.open(panel, true);
}

/// The tile with the largest share of the workspace, from the split weights.
/// The Setup column is left alone, as `reveal_panel` leaves it.
fn largest_tile(layout: &Layout<PanelInstance>) -> Option<u64> {
    fn walk(node: &LayoutNode<PanelInstance>, share: f32, largest: &mut Option<(u64, f32)>) {
        match node {
            LayoutNode::Split { weights, children, .. } => {
                for (child, weight) in children.iter().zip(weights) {
                    walk(child, share * weight, largest);
                }
            }
            LayoutNode::Tile { id, panels, .. } => {
                if !panels.contains(&PanelKind::Targets.primary())
                    && largest.is_none_or(|(_, area)| share > area)
                {
                    *largest = Some((*id, share));
                }
            }
        }
    }
    let mut largest = None;
    if let Some(root) = layout.root() {
        walk(root, 1.0, &mut largest);
    }
    largest.map(|(id, _)| id)
}

pub(crate) fn open_targets(layout: &mut Layout<PanelInstance>) {
    let targets = layout.new_tile(vec![PanelKind::Targets.primary()]);
    layout.root = Some(match layout.root.take() {
        Some(workspace) => LayoutNode::Split {
            axis: SplitAxis::Horizontal,
            weights: vec![0.32, 0.68],
            children: vec![targets, workspace],
        },
        None => targets,
    });
}

pub fn default_layout() -> Layout<PanelInstance> {
    use PanelKind::*;
    let mut layout = Layout::empty();
    let mut column = |panels: &[PanelKind], weights: Vec<f32>| LayoutNode::Split {
        axis: SplitAxis::Vertical,
        weights,
        children: panels
            .iter()
            .map(|kind| layout.new_tile(vec![kind.primary()]))
            .collect(),
    };
    // BKPT-Debug's visible default, using Studio's existing N-ary tiling engine.
    let left = column(
        &[Registers, CallStack, Breakpoints, Symbols],
        vec![0.201, 0.201, 0.268, 0.33],
    );
    let center = column(&[Source, EtmHistory], vec![0.67, 0.33]);
    let right = LayoutNode::Split {
        axis: SplitAxis::Vertical,
        weights: vec![0.67, 0.33],
        children: vec![
            layout.new_tile(vec![HardwareTrace.primary(), ItmConsole.primary(), PcSampling.primary()]),
            layout.new_tile(vec![Events.primary()]),
        ],
    };
    layout.root = Some(LayoutNode::Split {
        axis: SplitAxis::Horizontal,
        weights: vec![0.2, 0.544, 0.256],
        children: vec![left, center, right],
    });
    layout
}

/// The start of the Dev layout: reading code, with the registers of the chip beside it.
pub(crate) fn dev_layout() -> Layout<PanelInstance> {
    let mut layout = Layout::empty();
    let children = [PanelKind::Source, PanelKind::Peripherals]
        .map(|kind| layout.new_tile(vec![kind.primary()]))
        .into();
    layout.root = Some(LayoutNode::Split { axis: SplitAxis::Horizontal, weights: vec![0.72, 0.28], children });
    layout
}

#[cfg(test)]
mod tests {
    use super::*;
    use va_gpui_kit::layout::DropEdge;
    #[test]
    fn targets_opens_as_a_full_height_column_without_splitting_registers() {
        let mut layout = default_layout();
        let previous = layout.root.clone().unwrap();
        open_targets(&mut layout);
        let Some(LayoutNode::Split { axis, weights, children }) = &layout.root else { panic!("split"); };
        assert_eq!(*axis, SplitAxis::Horizontal);
        assert_eq!(weights, &[0.32, 0.68]);
        assert!(matches!(&children[0], LayoutNode::Tile { panels, .. } if panels == &[PanelKind::Targets.primary()]));
        assert_eq!(format!("{:?}", children[1]), format!("{previous:?}"));
    }
    fn tile_of(layout: &Layout<PanelInstance>, kind: PanelKind) -> Option<u64> {
        layout.tile_ids().into_iter().find(|id| {
            layout
                .tile_items(*id)
                .is_some_and(|items| items.contains(&kind.primary()))
        })
    }
    #[test]
    fn default_has_original_views_and_targets_can_be_opened() {
        let layout = default_layout();
        assert_eq!(layout.tile_count(), 8);
        assert_eq!(tile_of(&layout, PanelKind::ItmConsole), tile_of(&layout, PanelKind::HardwareTrace));
        assert_eq!(tile_of(&layout, PanelKind::PcSampling), tile_of(&layout, PanelKind::HardwareTrace));
        for kind in PanelKind::ALL {
            assert_eq!(
                layout.is_open(kind.primary()),
                !matches!(
                    kind,
                    PanelKind::Targets | PanelKind::Memory | PanelKind::Watch | PanelKind::Traces | PanelKind::Peripherals | PanelKind::CodeImpact | PanelKind::Evidence | PanelKind::DebugTimeline | PanelKind::EtmFunctions | PanelKind::EtmCallGraph | PanelKind::CapabilityGraph | PanelKind::Instruments | PanelKind::ViewAlyzerLog | PanelKind::ViewAlyzerTimeline | PanelKind::ViewAlyzerTraces | PanelKind::FaultAnalyzer
                )
            );
        }
        let mut layout = layout;
        layout.open(PanelKind::Targets.primary(), true);
        assert!(layout.is_open(PanelKind::Targets.primary()));
    }
    #[test]
    fn panels_can_tab_and_split_around_the_existing_editor() {
        let mut layout = default_layout();
        let editor = tile_of(&layout, PanelKind::Source).unwrap();
        layout.move_to_tile(PanelKind::Registers.primary(), editor);
        assert_eq!(
            layout.tile_items(editor).unwrap(),
            vec![PanelKind::Source.primary(), PanelKind::Registers.primary()]
        );
        layout.split_with(PanelKind::Registers.primary(), editor, DropEdge::Right);
        assert_ne!(tile_of(&layout, PanelKind::Registers), Some(editor));
        assert_eq!(tile_of(&layout, PanelKind::Source), Some(editor));
    }
    #[test]
    fn closing_and_reopening_keeps_other_views() {
        let mut layout = default_layout();
        layout.close(PanelKind::Source.primary());
        assert!(!layout.is_open(PanelKind::Source.primary()));
        layout.open(PanelKind::Source.primary(), true);
        layout.open(PanelKind::Targets.primary(), true);
        layout.open(PanelKind::Memory.primary(), true);
        layout.open(PanelKind::Watch.primary(), true);
        layout.open(PanelKind::Traces.primary(), true);
        layout.open(PanelKind::Peripherals.primary(), true);
        layout.open(PanelKind::CodeImpact.primary(), true);
        layout.open(PanelKind::Evidence.primary(), true);
        layout.open(PanelKind::DebugTimeline.primary(), true);
        layout.open(PanelKind::EtmFunctions.primary(), true);
        layout.open(PanelKind::EtmCallGraph.primary(), true);
        layout.open(PanelKind::CapabilityGraph.primary(), true);
        layout.open(PanelKind::Instruments.primary(), true);
        assert!(!layout.is_open(PanelKind::ViewAlyzerLog.primary()));
        reveal_panel(&mut layout, PanelKind::ViewAlyzerLog);
        for kind in [PanelKind::ViewAlyzerTimeline, PanelKind::ViewAlyzerTraces, PanelKind::FaultAnalyzer] {
            assert!(!layout.is_open(kind.primary()));
            reveal_panel(&mut layout, kind);
        }
        for kind in PanelKind::ALL {
            assert!(layout.is_open(kind.primary()), "{kind:?} should be open");
        }
    }

    #[test]
    fn each_kind_opens_once_and_keeps_the_editor() {
        let mut layout = default_layout();
        for kind in PanelKind::ALL {
            layout.open(kind.primary(), true);
            layout.open(kind.primary(), true);
        }
        assert_eq!(layout.open_panels().len(), PanelKind::ALL.len());
        assert!(layout.is_open(PanelKind::Source.primary()));
    }

    #[test]
    fn extra_views_tab_into_usable_columns_without_narrowing_targets() {
        let mut layout = default_layout();
        reveal_panel(&mut layout, PanelKind::Targets);
        let tile_count = layout.tile_count();
        let root_weights = match layout.root.as_ref().unwrap() {
            LayoutNode::Split { weights, .. } => weights.clone(),
            _ => panic!("split"),
        };
        for kind in [PanelKind::Watch, PanelKind::Peripherals, PanelKind::Memory, PanelKind::Traces, PanelKind::CodeImpact] {
            reveal_panel(&mut layout, kind);
        }
        assert_eq!(layout.tile_count(), tile_count);
        assert_eq!(tile_of(&layout, PanelKind::Watch), tile_of(&layout, PanelKind::Symbols));
        assert_eq!(tile_of(&layout, PanelKind::Peripherals), tile_of(&layout, PanelKind::Symbols));
        assert_eq!(tile_of(&layout, PanelKind::Memory), tile_of(&layout, PanelKind::Source));
        assert_eq!(tile_of(&layout, PanelKind::Traces), tile_of(&layout, PanelKind::Source));
        assert_eq!(tile_of(&layout, PanelKind::CodeImpact), tile_of(&layout, PanelKind::Source));
        assert!(matches!(layout.root.as_ref(), Some(LayoutNode::Split { weights, .. }) if *weights == root_weights));
    }

    #[test]
    fn reveal_preserves_custom_docking_and_recovers_closed_anchors() {
        let mut layout = default_layout();
        let source = tile_of(&layout, PanelKind::Source).unwrap();
        layout.add_to_tile(PanelKind::Watch.primary(), source);
        reveal_panel(&mut layout, PanelKind::Watch);
        assert_eq!(tile_of(&layout, PanelKind::Watch), Some(source));
        for kind in [PanelKind::Source, PanelKind::Traces, PanelKind::Memory, PanelKind::EtmHistory] {
            layout.close(kind.primary());
        }
        let tile_count = layout.tile_count();
        reveal_panel(&mut layout, PanelKind::Memory);
        assert_eq!(layout.tile_count(), tile_count);
        let mut layout = Layout::empty();
        reveal_panel(&mut layout, PanelKind::Memory);
        assert_eq!(layout.tile_count(), 1);
        let mut layout = Layout::empty();
        reveal_panel(&mut layout, PanelKind::Targets);
        reveal_panel(&mut layout, PanelKind::Memory);
        assert!(matches!(layout.root.as_ref(), Some(LayoutNode::Split { weights, .. }) if weights == &[0.32, 0.68]));
    }

    #[test]
    fn the_agent_opens_setup_in_its_own_column_not_on_the_code_tile() {
        let mut layout = default_layout();
        let code = tile_of(&layout, PanelKind::Source);
        reveal_agent_panel(&mut layout, PanelKind::Targets);
        let Some(LayoutNode::Split { axis, weights, children }) = &layout.root else { panic!("split"); };
        assert_eq!((*axis, weights.as_slice()), (SplitAxis::Horizontal, [0.32, 0.68].as_slice()));
        assert!(matches!(&children[0], LayoutNode::Tile { panels, .. } if panels == &[PanelKind::Targets.primary()]));
        assert_eq!(tile_of(&layout, PanelKind::Source), code);
        assert!(layout.is_active(PanelKind::Source.primary()), "Code keeps its tab in front");
        let tiles = layout.tile_count();
        reveal_agent_panel(&mut layout, PanelKind::Targets);
        assert_eq!(layout.tile_count(), tiles, "an open Setup is only shown");
    }

    #[test]
    fn code_impact_keeps_custom_docking_and_anchors_editor_views() {
        let mut layout = default_layout();
        let history = tile_of(&layout, PanelKind::EtmHistory).unwrap();
        layout.add_to_tile(PanelKind::CodeImpact.primary(), history);
        reveal_panel(&mut layout, PanelKind::CodeImpact);
        assert_eq!(tile_of(&layout, PanelKind::CodeImpact), Some(history));
        for kind in [PanelKind::Source, PanelKind::Traces, PanelKind::Memory, PanelKind::EtmHistory] {
            layout.close(kind.primary());
        }
        let tile_count = layout.tile_count();
        reveal_panel(&mut layout, PanelKind::Memory);
        assert_eq!(layout.tile_count(), tile_count);
        assert_eq!(tile_of(&layout, PanelKind::Memory), Some(history));
    }
}
