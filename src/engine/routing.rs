//! Routes are compiled once, off the audio thread. Project order puts a
//! group before all its inputs, so one reverse pass visits inputs first.
use crate::model::TrackId;
use std::collections::BTreeMap;

pub(super) struct Routing {
    pub layers: Vec<Vec<usize>>,
    pub latency: usize,
    paths: Vec<Path>,
}

struct Path {
    parent: Option<usize>,
    layer: usize,
    input: usize,
    output: usize,
}

impl Routing {
    pub fn new(tracks: impl Iterator<Item = (TrackId, Option<TrackId>, usize)>) -> Self {
        let mut indices = BTreeMap::new();
        let mut paths: Vec<_> = tracks
            .enumerate()
            .map(|(index, (id, parent, latency))| {
                indices.insert(id, index);
                Path {
                    parent: parent.map(|id| indices[&id]),
                    layer: 0,
                    input: 0,
                    output: latency,
                }
            })
            .collect();

        for index in (0..paths.len()).rev() {
            let path = &mut paths[index];
            path.output += path.input;
            if let Some(parent) = path.parent {
                let (layer, latency) = (path.layer, path.output);
                let up = &mut paths[parent];
                up.input = up.input.max(latency);
                up.layer = up.layer.max(layer + 1);
            }
        }
        let mut layers: Vec<Vec<usize>> = Vec::new();
        let mut latency = 0;
        for (index, path) in paths.iter().enumerate() {
            latency = latency.max(path.output);
            if path.layer >= layers.len() {
                layers.resize_with(path.layer + 1, Vec::new);
            }
            layers[path.layer].push(index);
        }
        Self {
            layers,
            latency,
            paths,
        }
    }

    pub fn latency_at(&self, index: usize) -> usize {
        self.paths[index].output
    }

    pub fn destination(&self, index: usize) -> Option<super::mix::GroupSend> {
        let path = &self.paths[index];
        path.parent.map(|group| super::mix::GroupSend {
            group,
            delay: self.paths[group].input - path.output,
        })
    }
}
