// SPDX-License-Identifier: GPL-3.0-or-later

//! Client side of the separately installed BKPT firmware tools.
//!
//! Studio never links the firmware tooling or its solver. It locates a
//! producer-built bundle, checks the bundle's own file inventory, writes
//! resolved configuration outside the bundle, and talks to the `bkpt-fw`
//! process through a reviewed set of commands.

pub mod agent;
pub mod bundle;
pub mod command;
pub mod graph;
pub mod plugin;

#[cfg(test)]
mod installed_bundle_tests {
    use crate::{
        bundle::{AgentModel, Bundle, Toolchain},
        command::{self, FirmwareTool, QUERY_TIMEOUT},
        graph::{self, CapabilityGraph},
    };
    use std::{path::PathBuf, sync::atomic::AtomicBool};

    /// Exercises the whole read path against a real bundle. Set
    /// `BKPT_FIRMWARE_BUNDLE_TEST` to a bundle folder to run it; without the
    /// variable there is no bundle on the machine to check and the test passes.
    #[test]
    fn real_bundle_verifies_and_yields_a_connected_graph() {
        let Some(root) = std::env::var_os("BKPT_FIRMWARE_BUNDLE_TEST").map(PathBuf::from) else {
            return;
        };
        let cancelled = AtomicBool::new(false);
        let bundle = Bundle::open(&root).expect("bundle manifest");
        bundle.verify(&cancelled).expect("bundle inventory");
        let data = tempfile::tempdir().expect("data directory");
        let runtime = bundle
            .write_runtime(data.path(), &Toolchain::default(), &AgentModel::default(), false)
            .expect("runtime configuration");
        let tool = FirmwareTool {
            executable: runtime.firmware_tool.clone(),
            config: runtime.firmware_config.clone(),
            cmake: None,
            path_prefix: Vec::new(),
        };
        let mut calls = 0;
        let mut run = |arguments: &[String]| {
            calls += 1;
            let reviewed = command::review(arguments)?;
            Ok(tool
                .run(&reviewed, &runtime.directory, QUERY_TIMEOUT, &cancelled)?
                .value)
        };
        let routes = run(&["routes".to_owned()]).expect("routes");
        let route = routes["architecture_catalogs"][0]
            .as_str()
            .expect("an architecture catalog route")
            .to_owned();
        let targets = graph::targets(&mut run, &route).expect("targets");
        let target = targets.first().expect("a target");
        let graph = CapabilityGraph::load(&mut run, &route, &target.id).expect("graph");
        let positions = graph.layout(false, &cancelled);
        eprintln!(
            "route {route} target {} nodes {} edges {} dangling {} groups {} calls {calls}",
            target.id,
            graph.nodes.len(),
            graph.edges.len(),
            graph.dangling.len(),
            graph.groups().len(),
        );
        assert!(graph.nodes.len() > 10, "expected a populated catalog");
        assert!(!graph.edges.is_empty());
        assert_eq!(positions.len(), graph.nodes.len());
        assert!(
            positions
                .iter()
                .all(|(x, y)| x.is_finite() && y.is_finite())
        );
    }
}
