//! LV2 presets can live in the instrument bundle or in separate installed bundles.

use super::{Lv2Backend, Preset, RDFS_LABEL};
use livi::lilv::node::{Node, Nodes};

const PRESET: &str = "http://lv2plug.in/ns/ext/presets#Preset";
const BANK: &str = "http://lv2plug.in/ns/ext/presets#bank";

fn related(world: &livi::World, plugin: &str) -> Option<Nodes> {
    let rdf = world.raw();
    rdf.plugins()
        .plugin(&rdf.new_uri(plugin))?
        .related(Some(&rdf.new_uri(PRESET)))
}

impl Lv2Backend {
    fn preset_world(&mut self) -> &livi::World {
        // Keep ordinary plugin scans fast and the running instance's metadata stable.
        self.preset_world.get_or_insert_with(|| {
            let bundle = self.plugin.raw().bundle_uri();
            let world = livi::World::with_load_bundle(bundle.as_uri().expect("LV2 bundle URI"));
            world.raw().load_all();
            world
        })
    }

    pub(super) fn list_presets(&mut self) -> Vec<Preset> {
        let plugin = self.plugin.uri();
        let world = self.preset_world();
        let rdf = world.raw();
        let bank = rdf.new_uri(BANK);
        let label = rdf.new_uri(RDFS_LABEL);
        let name = |node: &Node| {
            rdf.get(Some(node), Some(&label), None)
                .and_then(|n| n.as_str().map(str::to_owned))
                .filter(|text| !text.trim().is_empty())
        };
        let mut presets: Vec<_> = related(world, &plugin)
            .into_iter()
            .flatten()
            .filter_map(|node| {
                let id = node.as_uri()?.to_owned();
                rdf.load_resource(&node)?;
                let category = rdf.get(Some(&node), Some(&bank), None).and_then(|bank| {
                    rdf.load_resource(&bank)?;
                    name(&bank)
                });
                Some(Preset {
                    name: name(&node).unwrap_or_else(|| id.clone()),
                    id,
                    category,
                })
            })
            .collect();
        presets.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        presets
    }

    pub(super) fn apply_preset(&mut self, id: &str) -> Result<(), String> {
        let plugin = self.plugin.uri();
        let world = self.preset_world();
        let node = related(world, &plugin)
            .into_iter()
            .flatten()
            .find(|node| node.as_uri() == Some(id))
            .ok_or_else(|| format!("unknown LV2 preset {id} for {plugin}"))?;
        world
            .raw()
            .load_resource(&node)
            .ok_or_else(|| format!("cannot read LV2 preset {id}"))?;
        let features = self.live()?.shared.features.clone();
        let state = self
            .preset_world()
            .state_from_uri(&features, id)
            .map_err(|e| e.to_string())?;
        self.restore(&state, "")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn lists_the_factory_bank_and_refuses_a_foreign_uri_before_loading_audio() {
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR")).join("../km-test-plugin/lv2");
        let mut plugin = super::super::load(&bundle, "urn:kapellmeister:test-sine").unwrap();
        let presets = plugin.presets().unwrap();
        let plain = presets.iter().find(|p| p.id.ends_with(":plain")).unwrap();
        assert_eq!(plain.name, plain.id);
        let quiet = presets
            .into_iter()
            .find(|p| p.id == "urn:kapellmeister:test-sine:quiet")
            .unwrap();
        assert_eq!(quiet.name, "Quiet");
        assert_eq!(quiet.category.as_deref(), Some("Factory"));
        let error = plugin
            .load_preset("urn:other-instrument:quiet")
            .unwrap_err();
        assert!(error.contains("unknown LV2 preset"), "{error}");
    }
}
