//! Which strips currently host each plugin, including bypassed inserts.
use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Insert, Project};

#[derive(Default)]
pub(super) struct Usage {
    revision: Option<u64>,
    labels: BTreeMap<String, String>,
}

impl Usage {
    pub(super) fn refresh(&mut self, project: &Project) {
        if self.revision == Some(project.rev) {
            return;
        }
        self.revision = Some(project.rev);
        self.labels.clear();
        for track in &project.tracks {
            self.strip(
                &track.name,
                track.instrument.as_ref().map(|i| i.plugin.as_str()),
                &track.inserts,
            );
        }
        for bus in &project.buses {
            self.strip(&bus.name, None, &bus.inserts);
        }
        self.strip("Master", None, &project.master.inserts);
    }

    fn strip(&mut self, name: &str, instrument: Option<&str>, inserts: &[Insert]) {
        let plugins: BTreeSet<_> = instrument
            .into_iter()
            .chain(inserts.iter().map(|i| i.plugin.as_str()))
            .collect();
        for key in plugins {
            let label = self
                .labels
                .entry(key.into())
                .or_insert_with(|| "on ".into());
            if label != "on " {
                label.push_str(", ");
            }
            label.push_str(name);
        }
    }

    pub(super) fn label(&self, plugin: &str) -> &str {
        self.labels.get(plugin).map_or("Not in use", String::as_str)
    }
}
